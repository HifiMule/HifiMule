import { profileOptions as renderProfileOptions, bindProfileActions, isProfileAction, canonicalProfileId, displayProfile, type DeviceProfileSummary } from '../deviceProfiles';
import { deviceIconLabel } from '../deviceIcon';
import { escapeAttr, escapeHtml } from '../html';
// Basket Sidebar Component
// Displays the list of items selected for synchronization.

import { basketStore, BasketItem, autoFillSlotId, isAutoFillSlotId } from '../state/basket';
import { BasketArtwork } from './basketArtwork';
import { captureBasketMotion, animateBasketUpdate } from './basketMotion';
import { rpcCall, getImageUrl, fetchBrowseModes, fetchBrowsePlaylists, fetchPodcastShows } from '../rpc';
import { RepairModal } from './RepairModal';
import { InitDeviceModal } from './InitDeviceModal';
import { AutoFillPanel } from './AutoFillPanel';
import { AutoFillPipeline, defaultLegacyPipeline, normalizePipeline } from '../state/autoFill';
import { t } from '../i18n';
import { setPlaylistWriteCapability, invalidatePlaylistsCache } from '../state/libraryCache';
import { formatServerIdentity } from '../serverIdentity';
import type { ServerSummary, PodcastShow } from '../rpc';
import { plannedSelectionSize, selectionSize, syncCapacity, type SelectionSize, type SyncedCapacityItem, type SyncedCapacityTotals } from '../state/syncCapacity';
import { BasketEstimateCache, basketEstimateKey, type BasketEstimate } from '../state/basketEstimate';

interface StorageInfo {
    totalBytes: number;
    freeBytes: number;
    usedBytes: number;
    devicePath: string;
}

interface FolderInfo {
    name: string;
    relativePath: string;
    isManaged: boolean;
}

interface RootFoldersResponse {
    deviceName: string;
    devicePath: string;
    hasManifest: boolean;
    folders: FolderInfo[];
    managedCount: number;
    unmanagedCount: number;
    pendingDevicePath?: string;
    pendingDeviceFriendlyName?: string;
}

interface ConnectedDeviceSummary {
    rockbox?: {enabled?:boolean; importRatings?:boolean; format?:string; pathPrefix?:string};
    path: string;
    deviceId: string;
    name: string;
    icon?: string | null;
    managedPaths?: string[];
    playlistPath?: string | null;
    audiobookPath?: string | null;
    podcastPath?: string | null;
    reconcileBeforeSync?: boolean;
    folderArtwork?: { enabled?: boolean };
    transcodingProfileId?: string | null;
    deviceClass?: 'msc' | 'mtp';
}



interface SyncOperation {
    id: string;
    status: 'running' | 'complete' | 'failed' | 'cancelled';
    startedAt: string;
    currentFile: string | null;
    bytesCurrent: number;
    bytesTotal: number;
    bytesTransferred: number;
    totalBytes: number;
    averageReadingSpeedMbS?: number | null;
    averageWritingSpeedMbS?: number | null;
    filesCompleted: number;
    filesTotal: number;
    errors: Array<{ jellyfinId: string; filename: string; errorMessage: string }>;
    warnings?: string[];
}

function getBasename(path: string): string {
    const normalized = path.replace(/\\/g, '/');
    const segments = normalized.split('/');
    return segments[segments.length - 1] || path;
}

function formatSize(bytes: number): string {
    if (bytes >= 1024 * 1024 * 1024) {
        return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
    }
    return `${Math.round(bytes / (1024 * 1024))} MB`;
}

function formatReserveSize(bytes: number): string {
    return bytes > 0 && bytes < 1024 * 1024 ? `${Math.max(1, Math.ceil(bytes / 1024))} KB` : formatSize(bytes);
}

function renderSizeReserve(size: SelectionSize): string {
    return size.reserveBytes && size.reserveBytes > 0
        ? `<div class="basket-size-reserve">${t('basket.size.reserve', { size: formatReserveSize(size.reserveBytes) })}</div>` : '';
}

function displaySelectionSize(size: SelectionSize): string {
    return size.expectedBytes === undefined ? t('basket.size.reserved', { size: formatSize(size.selectedBytes) }) : formatSize(size.expectedBytes);
}

function renderCapacityBar(storageInfo: StorageInfo | null, projectedBytes: number, syncedItems: SyncedCapacityItem[] | SyncedCapacityTotals = [], size?: SelectionSize): string {
    if (!storageInfo) {
        // No device state (AC #5)
        if (projectedBytes > 0) {
            return `
                <div class="capacity-section capacity-no-device">
                    <div class="capacity-selection-total">${t('basket.capacity.selection', { size: formatSize(projectedBytes) })}</div>
                    <div class="capacity-bar-container capacity-bar-disabled">
                        <div class="capacity-bar">
                            <div class="capacity-segment capacity-grey" style="--seg-x: 0; --seg-w: 1;"></div>
                        </div>
                    </div>
                    <div class="capacity-no-device-label">
                        <sl-icon name="usb-drive" style="font-size: 0.9rem;"></sl-icon>
                        ${t('basket.no_device_connected')}
                    </div>
                </div>
            `;
        }
        return '';
    }

    const { totalBytes } = storageInfo;
    if (totalBytes === 0) return '';
    const capacity = syncCapacity(storageInfo, projectedBytes, syncedItems)!;
    const zone = capacity.zone;
    const usedPct = capacity.usedFraction * 100;
    const projectedPct = capacity.selectedFraction * 100;
    const freePct = capacity.freeFraction * 100;
    const remaining = capacity.remainingBytes;
    const hasAutofill = capacity.syncedAutofillBytes > 0;
    // Recorded usage is display-only: it does not change reclaimable sync capacity.
    const availableAfterAutofill = Math.max(remaining - capacity.syncedAutofillBytes, 0);
    const autofillFraction = hasAutofill ? Math.min(capacity.syncedAutofillBytes / totalBytes, capacity.freeFraction) : 0;
    const autofillStart = (usedPct + projectedPct) / 100;
    const freeStart = Math.min(autofillStart + autofillFraction, 1);
    const visibleFreeFraction = Math.max(capacity.freeFraction - autofillFraction, 0);
    const autofillMessage = hasAutofill ? t('basket.capacity.autofill_used', { size: formatSize(capacity.syncedAutofillBytes) }) : '';

    let statusMessage = '';
    let statusIcon = '';
    if (zone === 'green') {
        statusMessage = hasAutofill
            ? t('basket.capacity.available', { size: formatSize(availableAfterAutofill) })
            : t('basket.capacity.remaining', { size: formatSize(remaining) });
        // Healthy state is neutral, not green: capacity carries no warning here, so
        // it stays off the amber/red signal scale. Reserve color for thresholds.
        statusIcon = '<sl-icon name="check-circle" style="color: var(--ink-dim);"></sl-icon>';
    } else if (zone === 'amber') {
        statusMessage = t('basket.capacity.tight_fit', { size: formatSize(remaining) });
    } else {
        statusMessage = t('basket.capacity.exceeds', { size: formatSize(Math.abs(remaining)) });
    }

    // Pending-selection segment: Signal Cyan when healthy (the live "what you're
    // adding" indicator, per DESIGN.md §5), amber/red only as threshold overrides.
    const projectedColor = zone === 'green' ? 'var(--accent)'
        : zone === 'amber' ? 'var(--amber-warn)'
            : 'var(--sl-color-danger-500)';
    const barDescription = escapeAttr([t('basket.capacity.selection', { size: formatSize(projectedBytes) }),
        size?.expectedBytes !== undefined ? t('basket.size.expected', { size: formatSize(size.expectedBytes) }) : '',
        size?.reserveBytes !== undefined ? t('basket.size.reserve', { size: formatReserveSize(size.reserveBytes) }) : '', autofillMessage, statusMessage]
        .filter(Boolean).join('; '));

    return `
        <div class="capacity-section capacity-zone-${zone}">
            <div class="capacity-bar-container">
                <div class="capacity-bar" role="img" aria-label="${barDescription}">
                    <div class="capacity-segment capacity-used" style="--seg-x: 0; --seg-w: ${usedPct / 100};"></div>
                    <div class="capacity-segment capacity-projected" style="--seg-x: ${usedPct / 100}; --seg-w: ${projectedPct / 100}; background: ${projectedColor};"></div>
                    ${hasAutofill ? `<div class="capacity-segment capacity-autofill" style="--seg-x: ${autofillStart}; --seg-w: ${autofillFraction};"></div>` : ''}
                    <div class="capacity-segment capacity-free" style="--seg-x: ${freeStart}; --seg-w: ${hasAutofill ? visibleFreeFraction : freePct / 100};"></div>
                </div>
            </div>
            <div class="capacity-status">
                ${statusIcon}
                <span>${statusMessage}</span>
            </div>
            ${hasAutofill ? `<div class="capacity-autofill-status">
                <span class="capacity-autofill-swatch" aria-hidden="true"></span>
                <span>${autofillMessage}</span>
            </div>` : ''}
        </div>
    `;
}

export class BasketSidebar {

    private preparedCapacity: { key: string; size: SelectionSize } | null = null;
    private estimateCache = new BasketEstimateCache();
    private capacityRevision(): string {
        return JSON.stringify([this.selectedDevicePath, basketEstimateKey(this.currentDevice, this.currentServerId, basketStore.getItems(), this.forceSyncMode)]);
    }
    private plannedManualSize(): SelectionSize {
        if (this.preparedCapacity?.key === this.capacityRevision()) return this.preparedCapacity.size;
        const estimate = this.estimateCache?.get(this.capacityRevision());
        if (estimate) return selectionSize(estimate.selectedBytes, estimate.expectedBytes, estimate.reserveBytes);
        return plannedSelectionSize(basketStore.getItems().filter(item => !isAutoFillSlotId(item.id)), this.currentDevice?.plannedBitrateKbps);
    }
    private plannedManualBytes(): number {
        return this.plannedManualSize().selectedBytes;
    }
    private plannedItemSize(item: BasketItem): SelectionSize {
        const estimate = this.estimateCache?.get(this.capacityRevision())?.items.find(estimate =>
            estimate.id === item.id && estimate.serverId === (item.serverId ?? this.currentServerId));
        return estimate ? selectionSize(estimate.plannedBytes, estimate.expectedBytes, estimate.reserveBytes)
            : plannedSelectionSize([item], this.currentDevice?.plannedBitrateKbps);
    }
    private async refreshCapacityEstimate(refreshCached = false): Promise<void> {
        const targetDeviceId = this.getCurrentDeviceId(this.currentDevice);
        if (!targetDeviceId) {
            this.estimateCache.clear();
            return;
        }
        const key = this.capacityRevision();
        // Playlist/favorite membership may have changed on the server without
        // changing the local basket identity. Revalidate on an explicit sync,
        // while sharing any request that is already in flight.
        if (refreshCached) {
            this.preparedCapacity = null;
            if (this.estimateCache.get(key)) this.estimateCache.clear();
        }
        const basketItems = basketStore.getItems().filter(item => !isAutoFillSlotId(item.id));
        const wasCached = this.estimateCache.get(key) !== undefined;
        const estimate = await this.estimateCache.load(key, () => rpcCall('basket.estimate', {
            targetDeviceId, basketItems, force: this.forceSyncMode,
            expectedProfileId: this.currentDevice?.transcoding_profile_id ?? this.currentDevice?.transcodingProfileId ?? null,
            expectedProfileRevision: this.currentDevice?.plannedProfileRevision,
        }) as Promise<BasketEstimate>);
        if (!estimate || this.isDestroyed || key !== this.capacityRevision()) return;
        // Repair legacy persisted metadata in memory without marking the basket
        // dirty or starting another manifest save.
        basketStore.applyEstimatedMetadata(estimate.items);
        if (!wasCached) {
            this.syncSlotsFromPipelines();
            this.render();
        }
    }
    private selectedCapacity() {
        return syncCapacity(this.storageInfo, this.plannedManualBytes(), this.currentDevice?.syncedByteTotals ?? this.currentDevice?.synced_items ?? []);
    }
    private container: HTMLElement;
    private updateListener: () => void;
    private isDestroyed: boolean = false;
    private storageInfo: StorageInfo | null = null;
    private folderInfo: RootFoldersResponse | null = null;
    private isFoldersExpanded: boolean = false;
    private isSyncing: boolean = false;
    private currentOperationId: string | null = null;
    private currentOperation: SyncOperation | null = null;
    private pollingInterval: number | null = null;
    private daemonStateInterval: number | null = null;
    private showSyncComplete: boolean = false;
    private syncErrorMessages: string[] | null = null;
    private isDirtyManifest: boolean = false;
    private lastHydratedDeviceId: string | null = null;
    private artwork?: BasketArtwork;
    private currentServerId: string | null = null;
    // Server metadata for read-only basket group labels (Story 2.11 AC35).
    private serversById: Map<string, ServerSummary> = new Map();
    private syncSnapshotIds: string[] = [];
    // Auto-fill state (Story 12.6): one pipeline config per portable serverId, hydrated from
    // get_daemon_state.autoFill.pipelines. The legacy single enabled/maxBytes pair is gone — each
    // server's enable state and budget live in its pipeline.
    private autoFillPipelines: Map<string, AutoFillPipeline> = new Map();
    private autoSyncOnConnect: boolean = false;
    private etaText: string = t('basket.sync.calculating');
    // Multi-device hub state
    private connectedDevices: ConnectedDeviceSummary[] = [];
    private selectedDevicePath: string | null = null;
    private pendingDevicePath: string | null = null;
    private pendingDeviceFriendlyName: string | undefined = undefined;
    private currentDevice: any = null;
    private syncPreviewCleanupDevicePath: string | null = null;
    private forceSyncMode: boolean = false;
    // Cancel state
    private isCancelling: boolean = false;
    // Transfer stats captured at completion for the sync-complete screen
    private completedFilesCount: number = 0;
    private completedBytesCount: number = 0;
    private completedWarnings: string[] = [];
    private supportsPlaylistWrite: boolean = false;
    private destinationHub?: { mountDeviceChooser(host: HTMLElement | null): void };
    private focusedDestinationKey?: string;
    private syncMonitoringUnavailable = false;
    private syncPollRevision = 0;
    private requestSyncStatusCheck: (() => Promise<void>) | null = null;
    private syncAnnouncement?: HTMLElement;

    private ensureSyncAnnouncement(): HTMLElement {
        if (!this.syncAnnouncement) {
            this.syncAnnouncement = document.createElement('div');
            this.syncAnnouncement.className = 'sr-only';
            this.syncAnnouncement.setAttribute('role', 'status');
            this.syncAnnouncement.setAttribute('aria-live', 'polite');
            this.syncAnnouncement.setAttribute('aria-atomic', 'true');
            // Keep this node outside the sidebar's replaceable content.
            this.container.insertAdjacentElement('afterend', this.syncAnnouncement);
        }
        return this.syncAnnouncement;
    }

    private announceSync(message: string): void {
        const status = this.ensureSyncAnnouncement();
        if (status.textContent !== message) status.textContent = message;
    }

    private restoreSyncFocus(previous: Element | null, selector: string): void {
        if (!previous) return;
        const target = this.container.querySelector<HTMLElement>(selector);
        if (!target) return;
        void Promise.resolve((target as HTMLElement & { updateComplete?: Promise<boolean> }).updateComplete).then(() => {
            if (!this.isDestroyed && target.isConnected && document.activeElement === document.body) {
                target.focus({ preventScroll: true });
            }
        });
    }

    private renderSyncUnavailable(): void {
        if (this.container.querySelector('#sync-status-retry')) return;
        const focused = this.container.contains(document.activeElement) ? document.activeElement : null;
        this.container.innerHTML = `
            <div class="basket-header"><h2>${t('basket.sync.status_unavailable')}</h2></div>
            <div class="sync-progress-panel"><p>${t('basket.sync.status_unavailable_help')}</p></div>
            <div class="basket-footer">
                <sl-button id="sync-status-retry" variant="primary" style="width: 100%;">${t('basket.sync.check_status')}</sl-button>
            </div>`;
        this.container.querySelector('#sync-status-retry')?.addEventListener('click', () => {
            const button = this.container.querySelector('#sync-status-retry') as any;
            if (button.getAttribute('aria-busy') === 'true' || !this.requestSyncStatusCheck) return;
            // Keep the focused button mounted and focusable during reconciliation.
            button.setAttribute('aria-busy', 'true');
            button.setAttribute('aria-disabled', 'true');
            button.textContent = t('basket.sync.checking_status');
            this.announceSync(t('basket.sync.checking_status'));
            void this.requestSyncStatusCheck();
        });
        this.announceSync(t('basket.sync.status_unavailable_help'));
        this.restoreSyncFocus(focused, '#sync-status-retry');
    }

    constructor(container: HTMLElement) {
        this.container = container;
        this.ensureSyncAnnouncement();
        this.updateListener = () => this.refreshAndRender();
        // Custom clickable divs (device cards, folder toggle, repair banner) are
        // rendered as role="button". One delegated handler makes them keyboard-
        // operable; it lives on the persistent container, so it survives the
        // innerHTML re-renders that replace those elements.
        this.container.addEventListener('keydown', this.keyActivateHandler);
        this.init();
        this.startDaemonStatePolling();
    }

    // Enter/Space activates a synthetic (role="button") div, matching native
    // button semantics. Skips real interactive children so we never double-fire.
    private keyActivateHandler = (event: KeyboardEvent): void => {
        if (event.key !== 'Enter' && event.key !== ' ' && event.key !== 'Spacebar') return;
        const target = event.target as HTMLElement | null;
        const btn = target?.closest('[role="button"]') as HTMLElement | null;
        if (!btn || !this.container.contains(btn)) return;
        if (target !== btn && target?.closest('sl-button, sl-icon-button, button, a, input')) return;
        event.preventDefault();
        btn.click();
    };

    private init() {
        basketStore.addEventListener('update', this.updateListener);
        this.refreshAndRender();
    }

    private getCurrentDeviceId(currentDevice: any): string | null {
        return currentDevice?.deviceId ?? currentDevice?.device_id ?? null;
    }

    private getAutoSyncOnConnect(state: any): boolean {
        return state?.autoSyncOnConnect
            ?? state?.currentDevice?.autoSyncOnConnect
            ?? state?.currentDevice?.auto_sync_on_connect
            ?? false;
    }

    private async refreshAndRender() {
        if (this.isSyncing || this.showSyncComplete || this.syncErrorMessages !== null) {
            this.render();
            return;
        }
        const [storageResult, foldersResult, daemonStateResult] = await Promise.allSettled([
            rpcCall('device_get_storage_info'),
            rpcCall('device_list_root_folders'),
            rpcCall('get_daemon_state')
        ]);
        this.storageInfo = storageResult.status === 'fulfilled'
            ? storageResult.value as StorageInfo | null
            : null;
        this.folderInfo = foldersResult.status === 'fulfilled'
            ? foldersResult.value as RootFoldersResponse | null
            : null;
        this.isDirtyManifest = daemonStateResult.status === 'fulfilled'
            && (daemonStateResult.value as any)?.dirtyManifest === true;

        if (daemonStateResult.status === 'fulfilled' && daemonStateResult.value) {
            const state = daemonStateResult.value as any;
            // Story 2.13: currentServerId is the PORTABLE id (used to tag items and
            // build sync payloads) so the daemon can route by portable id and own
            // items never render locked.
            this.currentServerId = state.selectedServerPortableId ?? null;
            this.updateServersById(state.servers);
            basketStore.setActiveServerId(this.currentServerId);
            // Sync multi-device state so the hub renders correctly on every refreshAndRender,
            // not just during the 2s polling cycle.
            this.connectedDevices = state.connectedDevices ?? this.connectedDevices;
            this.pendingDevicePath = state.pendingDevicePath ?? null;
            this.pendingDeviceFriendlyName = state.pendingDeviceFriendlyName ?? undefined;
            // Use explicit field-presence check: if field present in response, use it (including null);
            // otherwise keep current. Fixes the null-coalescing bug where selectedDevicePath: null
            // would be ignored by the ?? operator.
            if ('selectedDevicePath' in state) {
                this.selectedDevicePath = state.selectedDevicePath;
            }
            basketStore.setPhysicalTargetAvailable(this.selectedDevicePath !== null);
            const currentDevice = state.currentDevice;
            this.currentDevice = currentDevice ?? null;
            const currentDeviceId = this.getCurrentDeviceId(currentDevice);
            if (currentDeviceId && currentDeviceId !== this.lastHydratedDeviceId) {
                this.lastHydratedDeviceId = currentDeviceId;
                this.autoSyncOnConnect = this.getAutoSyncOnConnect(state);
                // Await basket hydration before deriving auto-fill slots so that
                // getManualItemIds() and getManualSizeBytes() see the correct state (P1).
                try {
                    const res = await rpcCall('manifest_get_basket') as any;
                    if (res?.basketItems && Array.isArray(res.basketItems)) {
                        basketStore.setDaemonContext(res.targetDeviceId ?? currentDeviceId,res.basketHash ?? null);
                        basketStore.hydrateFromDaemon(res.basketItems);
                    }
                } catch (err) {
                    console.error("Failed to fetch basket", err);
                }
                // Story 12.6: hydrate every server's pipeline and (re)derive per-server slot cards.
                this.hydrateAutoFillPipelines(state.autoFill);
            } else if (currentDeviceId) {
                this.autoSyncOnConnect = this.getAutoSyncOnConnect(state);
                this.hydrateAutoFillPipelines(state.autoFill);
            } else if (!currentDevice) {
                if (this.lastHydratedDeviceId !== null) {
                    basketStore.clearForDevice();
                }
                this.lastHydratedDeviceId = null;
                this.autoFillPipelines.clear();
                this.autoSyncOnConnect = false;
            }
            const newSupportsPlaylist = (state.supportsPlaylistWrite === true);
            this.supportsPlaylistWrite = newSupportsPlaylist;
            setPlaylistWriteCapability(newSupportsPlaylist);
        }

        // Attach to daemon-initiated sync if one is running and we're not already tracking it
        if (!this.isSyncing && !this.showSyncComplete && this.syncErrorMessages === null) {
            if (daemonStateResult.status === 'fulfilled' && daemonStateResult.value) {
                const state = daemonStateResult.value as any;
                const activeOpId = state.activeOperationId as string | null;
                if (activeOpId) {
                    this.isSyncing = true;
                    this.currentOperationId = activeOpId;
                    this.currentOperation = null;
                    this.startPolling();
                    this.render();
                    return;
                }
            }
        }

        void this.refreshCapacityEstimate().catch(error => console.warn('[Basket] Estimate unavailable:', error));
        this.render();
    }

    public destroy() {
        this.isDestroyed = true;
        this.artwork?.destroy();
        this.syncAnnouncement?.remove();
        this.container.removeEventListener('keydown', this.keyActivateHandler);
        this.stopPolling();
        if (this.daemonStateInterval !== null) {
            clearInterval(this.daemonStateInterval);
            this.daemonStateInterval = null;
        }
        basketStore.removeEventListener('update', this.updateListener);
    }

    /** Loads every server's pipeline from `get_daemon_state.autoFill.pipelines` and (re)derives the
     * per-server slot cards. Safe to call on every refresh — the map fully replaces prior state. */
    private hydrateAutoFillPipelines(autoFill: any): void {
        this.autoFillPipelines.clear();
        const map = autoFill?.pipelines;
        let hydrated = false;
        if (map && typeof map === 'object') {
            for (const [serverId, raw] of Object.entries(map)) {
                this.autoFillPipelines.set(serverId, normalizePipeline(raw as any));
                hydrated = true;
            }
        }
        if (!hydrated && this.currentServerId) {
            const enabled = autoFill?.enabled === true;
            const maxBytes = typeof autoFill?.maxBytes === 'number' ? autoFill.maxBytes : undefined;
            if (enabled || maxBytes != null) {
                const legacyPipeline = defaultLegacyPipeline(maxBytes);
                legacyPipeline.enabled = enabled;
                this.autoFillPipelines.set(this.currentServerId, legacyPipeline);
            }
        }
        this.syncSlotsFromPipelines();
    }

    /** Reconciles the basket's auto-fill slot cards with the pipeline map: one slot per server with
     * an enabled pipeline, none otherwise. Other servers' slots are never touched by a change to
     * one server (AC11). */
    private syncSlotsFromPipelines(): void {
        // Drop slots whose server lost its enabled pipeline.
        for (const item of basketStore.getItems()) {
            if (!isAutoFillSlotId(item.id)) continue;
            const sid = item.serverId;
            const pipeline = sid ? this.autoFillPipelines.get(sid) : undefined;
            if (!sid || !pipeline || !pipeline.enabled) {
                basketStore.removeAutoFillSlot(item.id);
            }
        }
        // Ensure an up-to-date slot for every enabled pipeline.
        for (const [serverId, pipeline] of this.autoFillPipelines) {
            if (pipeline.enabled) this.upsertAutoFillSlot(serverId, pipeline);
        }
    }

    /** The local budget readout for a slot: the pipeline's byte ceiling capped by available device
     * capacity, else all available capacity (AC12 — derived locally, no RPC). */
    private slotSizeBytes(pipeline: AutoFillPipeline): number {
        const available = this.selectedCapacity()?.autofillCapacityBytes ?? 0;
        const max = pipeline.budget.maxBytes;
        if (typeof max === 'number') {
            return this.storageInfo ? Math.min(max, available) : max;
        }
        return available;
    }

    private upsertAutoFillSlot(serverId: string, pipeline: AutoFillPipeline): void {
        basketStore.setAutoFillSlot({
            id: autoFillSlotId(serverId),
            name: t('basket.autofill.name'),
            type: 'AutoFillSlot',
            serverId,
            childCount: 0,
            sizeTicks: pipeline.budget.targetDurationSecs
                ? pipeline.budget.targetDurationSecs * 10_000_000
                : 0,
            sizeBytes: this.slotSizeBytes(pipeline),
        });
    }

    /** Persists one server's pipeline (AC1). Updates local state + slot card only after save. */
    private async persistPipeline(serverId: string, pipeline: AutoFillPipeline): Promise<void> {
        try {
            await rpcCall('autoFill.setPipeline', { serverId, pipeline });
            this.autoFillPipelines.set(serverId, normalizePipeline(pipeline));
            this.syncSlotsFromPipelines();
            this.render();
        } catch (err) {
            console.error('[AutoFill] Failed to persist pipeline:', err);
            window.dispatchEvent(new CustomEvent('toast', { detail: { type: 'error', message: t('basket.autofill.save_failed') } }));
        }
    }

    /** Opens the pipeline-builder panel for the selected server (AC6). */
    private async openAutoFillPanel(): Promise<void> {
        const serverId = this.currentServerId;
        if (!serverId) return;
        const serverLabel = this.serverDisplayLabel(serverId);
        const existing = this.autoFillPipelines.get(serverId);
        // A brand-new server starts from a disabled default-legacy pipeline (one-click → enable).
        const initial: AutoFillPipeline = existing ?? { ...defaultLegacyPipeline(), enabled: false };

        let modes: any[] = [];
        try {
            modes = await fetchBrowseModes();
        } catch (err) {
            console.error('[AutoFill] Failed to fetch browse modes:', err);
        }
        let playlists: any[] = [];
        if (modes.includes('playlists')) {
            try {
                playlists = (await fetchBrowsePlaylists()).playlists ?? [];
            } catch (err) {
                console.error('[AutoFill] Failed to fetch playlists:', err);
            }
        }
        const podcastShows: PodcastShow[] = [];
        if (modes.includes('podcasts')) {
            try {
                for (let offset = 0; offset < 10_000;) {
                    const page = await fetchPodcastShows(offset, 100);
                    podcastShows.push(...page.shows);
                    offset += page.shows.length;
                    if (page.shows.length === 0 || offset >= page.total) break;
                }
            } catch (err) {
                console.error('[AutoFill] Failed to fetch podcast shows:', err);
            }
        }

        // Capacity available for this fill (free − manual), derived identically to slotSizeBytes so
        // the preview's capped maxBytes matches the slot-card readout. Undefined when no device is
        // connected → the daemon falls back to device free bytes.
        const availableBytes = this.selectedCapacity()?.autofillCapacityBytes;

        const panel = new AutoFillPanel({
            serverId,
            serverLabel,
            pipeline: initial,
            modes,
            playlists,
            podcastShows,
            onSave: (pipeline) => { void this.persistPipeline(serverId, pipeline); },
            excludeItemIds: basketStore.getManualItemIdsForServer(serverId),
            availableBytes,
            formatSize,
        });
        await panel.open();
    }

    /** True when the selected server has an enabled auto-fill pipeline. */
    private selectedServerAutoFillEnabled(): boolean {
        const sid = this.currentServerId;
        return !!sid && (this.autoFillPipelines.get(sid)?.enabled ?? false);
    }

    /** A stable, order-independent signature of a per-server pipelines map, used by the 2s poll to
     * detect when a manifest write elsewhere changed the auto-fill config. Both sides are normalized
     * so the daemon's omit-when-unset shape compares equal to the UI's fully-populated form. */
    private pipelinesSignature(map: any): string {
        if (!map || typeof map !== 'object') return '{}';
        const keys = Object.keys(map).sort();
        return JSON.stringify(keys.map((k) => [k, normalizePipeline(map[k])]));
    }

    /** True when any server has an enabled auto-fill pipeline (gates the empty-basket sync button). */
    private anyAutoFillEnabled(): boolean {
        for (const pipeline of this.autoFillPipelines.values()) {
            if (pipeline.enabled) return true;
        }
        return false;
    }

    private bindAutoFillEvents() {
        const configureBtn = this.container.querySelector('#configure-auto-fill-btn');
        if (configureBtn) {
            configureBtn.addEventListener('click', () => { void this.openAutoFillPanel(); });
        }

        const autoSyncToggle = this.container.querySelector('#auto-sync-toggle');
        if (autoSyncToggle) {
            (autoSyncToggle as any).checked = this.autoSyncOnConnect;
            autoSyncToggle.addEventListener('sl-change', (e: Event) => {
                this.autoSyncOnConnect = (e.target as HTMLInputElement).checked;
                // auto-sync-on-connect is server-independent (decoupled from per-server pipelines):
                // persist via the device-scoped RPC, never through autoFill.setPipeline.
                void this.persistAutoSyncOnConnect();
            });
        }
    }

    private async persistAutoSyncOnConnect(): Promise<void> {
        const deviceId = this.getCurrentDeviceId(this.currentDevice);
        if (!deviceId) return;
        try {
            await rpcCall('device_set_auto_sync_on_connect', { deviceId, enabled: this.autoSyncOnConnect });
        } catch (err) {
            console.error('[AutoFill] Failed to persist auto-sync-on-connect:', err);
        }
    }

    private bindDeviceHubEvents(): void {
        this.container.querySelectorAll('.device-settings-btn').forEach(btn => {
            btn.addEventListener('click', (event) => {
                event.stopPropagation();
                void this.openDeviceSettings();
            });
        });
    }

    private selectedDeviceSummary(): ConnectedDeviceSummary | null {
        return this.connectedDevices.find(d => d.path === this.selectedDevicePath) ?? this.connectedDevices[0] ?? null;
    }

    public async openDeviceSettings(): Promise<void> {
        const selected = this.selectedDeviceSummary();
        const current = this.currentDevice ?? {};
        if (!selected) return;

        let profiles: DeviceProfileSummary[] = [];
        try {
            profiles = (await rpcCall('device_profiles.list') as DeviceProfileSummary[]).map(displayProfile);
        } catch (err) {
            profiles = [{ id: 'passthrough', ownership: 'system', name: t('basket.profile.no_transcoding'), description: t('basket.profile.no_transcoding_desc') }];
        }

        const musicFolder = selected.managedPaths?.[0]
            ?? current.managed_paths?.[0]
            ?? current.managedPaths?.[0]
            ?? '';
        const playlistFolder = selected.playlistPath
            ?? current.playlistPath
            ?? current.playlist_path
            ?? '';
        const audiobookFolder = selected.audiobookPath ?? current.audiobookPath ?? current.audiobook_path ?? '';
        const reconcileBeforeSync = selected.reconcileBeforeSync ?? current.reconcileBeforeSync ?? false;
        const folderArtwork = selected.folderArtwork ?? current.folderArtwork ?? {};
        const rockbox = selected.rockbox ?? current.rockbox ?? {};
        const rockboxDisabled = selected.deviceClass === 'mtp' ? 'disabled' : '';
        const podcastFolder = selected.podcastPath ?? current.podcastPath ?? current.podcast_path ?? '';
        let selectedIcon = selected.icon || 'usb-drive';
        const selectedProfileId = canonicalProfileId(profiles, selected.transcodingProfileId
            ?? current.transcodingProfileId
            ?? current.transcoding_profile_id
            ?? 'passthrough');
        const profileOptions = renderProfileOptions(profiles);
        const selectedProfile = profiles.find(profile => profile.id === selectedProfileId)
            ?? profiles.find(profile => profile.id === 'passthrough');
        const canConfirmPassthrough = selected.deviceClass === 'msc' && selectedProfileId === 'passthrough'
            && (current.transcoding_profile_dirty === true || current.transcodingProfileDirty === true);
        const dialog = document.createElement('sl-dialog') as any;
        dialog.label = t('basket.device.settings');
        dialog.className = 'device-settings-dialog';
        dialog.innerHTML = `
            <div class="device-settings-form">
                <sl-input id="device-settings-name" label="${t('basket.device.name')}" value="${escapeAttr(selected.name || selected.deviceId)}"></sl-input>
                <div>
                    <div id="device-settings-icon-label" class="device-settings-label">${t('basket.device.icon')}</div>
                    <div id="device-settings-icon-picker" class="device-settings-icon-picker" role="group" aria-labelledby="device-settings-icon-label">
                        ${['usb-drive', 'phone-fill', 'watch', 'sd-card', 'headphones', 'music-note-list'].map(icon => `
                            <button type="button" aria-pressed="${icon === selectedIcon}" class="init-icon-tile ${icon === selectedIcon ? 'selected' : ''}"
                                 data-icon="${icon}">
                                <sl-icon name="${icon}" aria-hidden="true"></sl-icon>
                                <span>${deviceIconLabel(icon)}</span>
                            </button>
                        `).join('')}
                    </div>
                </div>
                <sl-select id="device-settings-transcoding-profile" label="${t('basket.device.transcoding_profile')}" value="${escapeAttr(selectedProfileId)}">
                    ${profileOptions}
                </sl-select>
                <div id="device-settings-transcoding-desc" class="device-settings-description">
                    ${escapeAttr(selectedProfile?.description ?? '')}
                </div>
                ${canConfirmPassthrough ? `
                    <div id="device-settings-profile-recovery">
                        <p class="device-settings-description">${t('basket.device.profile_recovery_description')}</p>
                        <sl-checkbox id="device-settings-profile-confirm">${t('basket.device.profile_recovery_confirmation')}</sl-checkbox>
                        <sl-button id="device-settings-profile-recover" disabled>${t('basket.device.profile_recovery_action')}</sl-button>
                    </div>
                ` : ''}
                <sl-input id="device-settings-music" label="${t('basket.device.music_folder')}" value="${escapeAttr(musicFolder)}"></sl-input>
                <sl-input id="device-settings-audiobook" label="${t('basket.device.audiobook_folder')}" placeholder="${escapeAttr(musicFolder)}" value="${escapeAttr(audiobookFolder)}"></sl-input>
                <sl-input id="device-settings-podcast" label="${t('basket.device.podcast_folder')}" placeholder="${escapeAttr(musicFolder)}" value="${escapeAttr(podcastFolder)}"></sl-input>
                <sl-input id="device-settings-playlist" label="${t('basket.device.playlist_folder')}" placeholder="${escapeAttr(musicFolder)}" value="${escapeAttr(playlistFolder ?? '')}"></sl-input>
                <sl-checkbox id="device-settings-reconcile" ${reconcileBeforeSync ? 'checked' : ''} help-text="${t('basket.device.reconcile_hint')}">${t('basket.device.reconcile_before_sync')}</sl-checkbox>
                <sl-checkbox id="device-settings-artwork" ${folderArtwork.enabled ? 'checked' : ''} help-text="${t('basket.device.artwork_hint')}">${t('basket.device.artwork')}</sl-checkbox>
<sl-details summary="${t('rockbox.title')}"><p class="profile-help">${t('rockbox.help')}</p>
    <sl-checkbox id="device-rockbox-enabled" ${rockbox.enabled ? 'checked' : ''} ${rockboxDisabled}>${t('rockbox.maintain')}</sl-checkbox>
    <sl-checkbox id="device-rockbox-ratings" ${rockbox.importRatings ? 'checked' : ''} ${rockboxDisabled} help-text="${escapeAttr(t('rockbox.ratings_help'))}">${t('rockbox.ratings')}</sl-checkbox>
    <sl-select id="device-rockbox-format" label="${t('rockbox.format')}" value="${escapeAttr(rockbox.format ?? '4.0')}" ${rockboxDisabled}><sl-option value="4.0">Rockbox 4.0</sl-option><sl-option value="3.15">Rockbox 3.15</sl-option></sl-select>
    <sl-input id="device-rockbox-prefix" label="${t('rockbox.prefix')}" value="${escapeAttr(rockbox.pathPrefix ?? '/')}" ${rockboxDisabled} help-text="${escapeAttr(t('rockbox.prefix_help'))}"></sl-input></sl-details>
                ${current.registeredOnHost === false ? `
                    <sl-checkbox id="device-settings-scrobble">${t('basket.device.allow_scrobbling')}</sl-checkbox>
                ` : ''}
                <sl-alert id="device-settings-error" variant="danger" closable style="display:none;"></sl-alert>
            </div>
            <sl-button slot="footer" variant="default" id="device-settings-cancel">${t('basket.actions.cancel')}</sl-button>
            <sl-button slot="footer" variant="primary" id="device-settings-save">
                <sl-icon slot="prefix" name="check2"></sl-icon>
                ${t('basket.actions.save')}
            </sl-button>
        `;
        document.body.appendChild(dialog);
        dialog.querySelectorAll('.init-icon-tile').forEach((tile: Element) => {
            tile.addEventListener('click', () => {
                selectedIcon = (tile as HTMLElement).dataset.icon ?? 'usb-drive';
                dialog.querySelectorAll('.init-icon-tile').forEach((t: Element) => {
                    const el = t as HTMLElement;
                    const isSelected = el.dataset.icon === selectedIcon;
                    el.classList.toggle('selected', isSelected);
                    el.setAttribute('aria-pressed', String(isSelected));
                });
            });
        });
        const profileSelect = dialog.querySelector('#device-settings-transcoding-profile') as any;
        const profileDesc = dialog.querySelector('#device-settings-transcoding-desc') as HTMLElement | null;
        const profileRecovery = dialog.querySelector('#device-settings-profile-recovery') as HTMLElement | null;
        const profileConfirmation = dialog.querySelector('#device-settings-profile-confirm') as any;
        const profileRecoveryButton = dialog.querySelector('#device-settings-profile-recover') as any;
        profileConfirmation?.addEventListener('sl-change', () => {
            profileRecoveryButton.disabled = !profileConfirmation.checked;
        });
        profileRecoveryButton?.addEventListener('click', async () => {
            if (profileRecoveryButton.loading || !profileConfirmation.checked) return;
            const error = dialog.querySelector('#device-settings-error') as any;
            profileRecoveryButton.loading = true;
            try {
                await rpcCall('device.confirm_passthrough_profile', { deviceId: selected.deviceId, confirmed: true });
                dialog.hide();
                await this.refreshAndRender();
            } catch (err) {
                error.textContent = err instanceof Error ? err.message : String(err);
                error.style.display = '';
                error.open = true;
            } finally {
                profileRecoveryButton.loading = false;
            }
        });
        const musicInput = dialog.querySelector('#device-settings-music') as any;
        const audiobookInput = dialog.querySelector('#device-settings-audiobook') as any;
        const podcastInput = dialog.querySelector('#device-settings-podcast') as any;
        const playlistInput = dialog.querySelector('#device-settings-playlist') as any;
        const editedFolders = new Set<string>();
        for (const [key, input] of [['music', musicInput], ['audiobooks', audiobookInput], ['podcasts', podcastInput], ['playlists', playlistInput]] as const) {
            input?.addEventListener('sl-input', () => editedFolders.add(key));
        }
        const applyProfile = (id: string, profile?: DeviceProfileSummary) => {
            if (profileRecovery) profileRecovery.hidden = id !== 'passthrough';
            if (profileConfirmation) {
                profileConfirmation.checked = false;
                profileRecoveryButton.disabled = true;
            }
            if (profileDesc) profileDesc.textContent = profile?.description ?? '';
            if (profile) {
                if (!editedFolders.has('music')) musicInput.value = profile.defaultMusicFolder ?? musicInput.value ?? '';
                if (!editedFolders.has('audiobooks')) audiobookInput.value = profile.defaultAudiobookFolder ?? audiobookInput.value ?? '';
                if (!editedFolders.has('podcasts')) podcastInput.value = profile.defaultPodcastFolder ?? podcastInput.value ?? '';
                if (!editedFolders.has('playlists')) playlistInput.value = profile.defaultPlaylistFolder ?? playlistInput.value ?? '';
                playlistInput.placeholder = musicInput.value ?? '';
            }
        };
        bindProfileActions(profileSelect, selectedProfileId, profiles, (_profiles, saved) => applyProfile(saved.id,saved));
        profileSelect?.addEventListener('sl-change', (event: any) => {
            if (isProfileAction(event.target.value)) return;
            applyProfile(event.target.value, profiles.find(profile => profile.id === event.target.value));
        });
        dialog.querySelector('#device-settings-cancel')?.addEventListener('click', () => dialog.hide());
        dialog.querySelector('#device-settings-save')?.addEventListener('click', async () => {
            const saveButton = dialog.querySelector('#device-settings-save') as any;
            // Guard against a rapid double-click firing two device.update_manifest writes.
            if (saveButton?.loading) return;
            const error = dialog.querySelector('#device-settings-error') as HTMLElement | null;
            if (saveButton) saveButton.loading = true;
            if (error) error.style.display = 'none';
            try {
                const musicFolderValue = ((dialog.querySelector('#device-settings-music') as any)?.value ?? '').trim();
                const playlistFolderValue = ((dialog.querySelector('#device-settings-playlist') as any)?.value ?? '').trim();
                const audiobookFolderValue = ((dialog.querySelector('#device-settings-audiobook') as any)?.value ?? '').trim();
                const podcastFolderValue = ((dialog.querySelector('#device-settings-podcast') as any)?.value ?? '').trim();
                if (isProfileAction(profileSelect.value)) return;
                const payload: Record<string, unknown> = {
                    deviceId: selected.deviceId,
                    name: (dialog.querySelector('#device-settings-name') as any)?.value ?? '',
                    icon: selectedIcon || null,
                    transcodingProfileId: (dialog.querySelector('#device-settings-transcoding-profile') as any)?.value ?? 'passthrough',
                    reconcileBeforeSync: (dialog.querySelector('#device-settings-reconcile') as any)?.checked === true,
                    folderArtwork: { enabled: (dialog.querySelector('#device-settings-artwork') as any)?.checked === true },
                    rockbox:{enabled:(dialog as any).querySelector('#device-rockbox-enabled')?.checked === true,importRatings:(dialog as any).querySelector('#device-rockbox-ratings')?.checked === true,format:(dialog as any).querySelector('#device-rockbox-format')?.value ?? '4.0',pathPrefix:(dialog as any).querySelector('#device-rockbox-prefix')?.value?.trim() ?? '/'},
                    playlistFolderPath: playlistFolderValue,
                    audiobookFolderPath: audiobookFolderValue,
                    podcastFolderPath: podcastFolderValue,
                };
                if (musicFolderValue !== '') {
                    payload.musicFolderPath = musicFolderValue;
                }
                if ((dialog.querySelector('#device-settings-scrobble') as any)?.checked === true) {
                    payload.allowAutomaticScrobbling = true;
                }
                const result = await rpcCall('device.update_manifest', payload) as any;
                this.syncPreviewCleanupDevicePath = result?.relocationRequired === true ? selected.path : null;
                dialog.hide();
                await this.refreshAndRender();
            } catch (err) {
                const message = typeof err === 'string' ? err : (err instanceof Error ? err.message : String(err));
                if (error) {
                    error.textContent = message;
                    error.style.display = '';
                    (error as any).open = true;
                }
            } finally {
                if (saveButton) saveButton.loading = false;
            }
        });
        dialog.addEventListener('sl-after-hide', (event: Event) => {
            if (event.target === dialog) {
                dialog.remove();
            }
        });
        await customElements.whenDefined('sl-dialog');
        await customElements.whenDefined('sl-select');
        await (dialog as any).updateComplete;
        dialog.show();
    }

    private renderAutoFillControls(): string {
        const hasDevice = this.folderInfo?.hasManifest ?? false;
        if (!hasDevice) return '';

        // Story 12.6: the single toggle+slider is replaced by a "Configure" affordance that opens
        // the pipeline-builder panel, scoped to the selected server. Disabled when no server is
        // selected (AC6). A short caption reflects the selected server's enable state.
        const noServer = !this.currentServerId;
        const enabled = this.selectedServerAutoFillEnabled();
        const caption = noServer
            ? t('basket.autofill.select_server')
            : enabled ? t('basket.autofill.enabled_summary') : t('basket.autofill.hint');

        return `
            <div class="auto-fill-controls">
                <div class="auto-fill-toggle-row">
                    <sl-button id="configure-auto-fill-btn" size="small" ${noServer ? 'disabled' : ''}>
                        <sl-icon slot="prefix" name="stars"></sl-icon>
                        ${t('basket.autofill.configure')}
                    </sl-button>
                    <span class="auto-fill-caption">${caption}</span>
                </div>
                <div class="auto-fill-toggle-row">
                    <sl-switch id="auto-sync-toggle" size="small" ${this.autoSyncOnConnect ? 'checked' : ''}>
                        ${t('basket.autofill.auto_sync_on_connect')}
                    </sl-switch>
                </div>
                <div class="auto-fill-caption auto-fill-caption--sub">
                    ${t('basket.autofill.auto_sync_hint')}
                </div>
            </div>
        `;
    }

    private startDaemonStatePolling() {
        if (this.daemonStateInterval !== null) return;
        this.daemonStateInterval = window.setInterval(async () => {
            if (this.isDestroyed || this.isSyncing || this.showSyncComplete || this.syncErrorMessages) return;
            try {
                const daemonStateResult = await rpcCall('get_daemon_state') as any;
                const newDirty = daemonStateResult?.dirtyManifest === true;
                const newPendingPath = daemonStateResult?.pendingDevicePath ?? null;
                const pendingDeviceChanged = newPendingPath !== this.pendingDevicePath;

                const currentDevice = daemonStateResult?.currentDevice;
                this.currentDevice = currentDevice ?? null;
                const newSupportsPlaylist = daemonStateResult?.supportsPlaylistWrite === true;
                if (newSupportsPlaylist !== this.supportsPlaylistWrite) {
                    this.supportsPlaylistWrite = newSupportsPlaylist;
                    setPlaylistWriteCapability(newSupportsPlaylist);
                }
                // Story 2.13: PORTABLE id (see refreshAndRender above).
                this.currentServerId = daemonStateResult?.selectedServerPortableId ?? null;
                this.updateServersById(daemonStateResult?.servers);
                basketStore.setActiveServerId(this.currentServerId);
                const currentDeviceId = this.getCurrentDeviceId(currentDevice);
                const isNewDevice = currentDeviceId && currentDeviceId !== this.lastHydratedDeviceId;
                const deviceDisconnected = !currentDevice && this.lastHydratedDeviceId !== null;
                const activeOperationId = daemonStateResult?.activeOperationId ?? null;

                // Detect multi-device changes
                const newConnectedDevices: ConnectedDeviceSummary[] = daemonStateResult?.connectedDevices ?? [];
                // Use explicit null check so that selectedDevicePath: null from daemon clears local state
                const newSelectedDevicePath: string | null =
                    'selectedDevicePath' in (daemonStateResult ?? {})
                        ? daemonStateResult.selectedDevicePath
                        : this.selectedDevicePath;
                const deviceCountChanged = newConnectedDevices.length !== this.connectedDevices.length;
                const selectedDeviceChanged = newSelectedDevicePath !== this.selectedDevicePath;
                if (selectedDeviceChanged || deviceDisconnected || activeOperationId) {
                    this.syncPreviewCleanupDevicePath = null;
                }
                const autoPrefsChanged = currentDevice
                    && (
                        this.pipelinesSignature(daemonStateResult?.autoFill?.pipelines)
                            !== this.pipelinesSignature(Object.fromEntries(this.autoFillPipelines))
                        || this.getAutoSyncOnConnect(daemonStateResult) !== this.autoSyncOnConnect
                    );
                this.connectedDevices = newConnectedDevices;
                this.selectedDevicePath = newSelectedDevicePath;
                basketStore.setPhysicalTargetAvailable(this.selectedDevicePath !== null);
                this.pendingDevicePath = newPendingPath;
                this.pendingDeviceFriendlyName = daemonStateResult?.pendingDeviceFriendlyName ?? undefined;
                void this.refreshCapacityEstimate().catch(error => console.warn('[Basket] Estimate unavailable:', error));

                if (newDirty !== this.isDirtyManifest || pendingDeviceChanged || isNewDevice || deviceDisconnected || activeOperationId || deviceCountChanged || selectedDeviceChanged || autoPrefsChanged) {
                    this.isDirtyManifest = newDirty;
                    if (pendingDeviceChanged || isNewDevice || deviceDisconnected || activeOperationId || deviceCountChanged || selectedDeviceChanged || autoPrefsChanged) {
                        // Let refreshAndRender handle the hydration/attach logic reliably on state change (F5)
                        await this.refreshAndRender();
                    } else {
                        this.refreshAndRender();
                    }
                }
            } catch (err) {
                // Ignore transient errors
            }
        }, 2000);
    }


    /** Mount the daemon-owned device chooser after each Basket re-render. */
    public setDestinationHub(destinationHub: { mountDeviceChooser(host: HTMLElement | null): void }): void {
        this.destinationHub = destinationHub;
        this.mountDestinationHub();
    }

    private renderDestinationChooserHost(): string {
        return '<div class="basket-device-chooser" aria-label="Device selection"></div>';
    }

    private mountDestinationHub(): void {
        this.destinationHub?.mountDeviceChooser(this.container.querySelector('.basket-device-chooser'));
        if (this.focusedDestinationKey) {
            this.container.querySelector<HTMLElement>(`[data-destination-key="${this.focusedDestinationKey}"]`)?.focus();
            this.focusedDestinationKey = undefined;
        }
    }

    private renderDeviceFolders(): string {
        if (!this.folderInfo) {
            // No device state (AC #5)
            return `
                <div class="device-folders-panel">
                    <div class="capacity-no-device-label" style="opacity: 0.7;">
                        <sl-icon name="usb-drive" style="font-size: 0.9rem;"></sl-icon>
                        ${t('basket.device.connect_to_view_folders')}
                    </div>
                </div>
            `;
        }

        const { folders, managedCount, unmanagedCount, hasManifest } = this.folderInfo;

        // Show Initialize Device banner when device is connected but has no manifest
        if (!hasManifest) {
            return `
                <div class="device-folders-panel">
                    <div class="dirty-manifest-banner" id="open-init-device-btn" title="${t('basket.device.initialize_title')}">
                        <sl-icon name="usb-drive"></sl-icon>
                        <div class="dirty-manifest-banner-text">
                            <strong>${t('basket.device.new_detected')}</strong>
                            ${t('basket.device.click_initialize')}
                        </div>
                        <sl-button size="small" variant="primary" id="init-device-btn">${t('basket.device.initialize')}</sl-button>
                    </div>
                </div>
            `;
        }

        const relocationBanner = this.syncPreviewCleanupDevicePath === this.folderInfo.devicePath ? `
            <div class="dirty-manifest-banner device-relocation-banner">
                <sl-icon name="arrow-repeat"></sl-icon>
                <div class="dirty-manifest-banner-text">
                    <strong>${t('basket.device.folder_layout_changed')}</strong>
                    ${t('basket.device.relocation_hint')}
                </div>
            </div>
        ` : '';

        const isMtp = this.folderInfo.devicePath.toLowerCase().startsWith('mtp://');
        const unmanagedSummary = isMtp
            ? t('basket.device.mtp_no_folder_enum')
            : t('basket.device.protected_count', { count: unmanagedCount });

        let content = `
            <div class="device-folders-panel">
                ${relocationBanner}
                <div class="device-folders-header" id="device-folders-toggle"
                     role="button" tabindex="0" aria-expanded="${this.isFoldersExpanded ? 'true' : 'false'}">
                    <h3>${t('basket.device.folders')}</h3>
                    <div style="display: flex; align-items: center; gap: 0.5rem;">
                        <span class="device-folders-summary">${t('basket.device.managed_count', { count: managedCount })} | ${unmanagedSummary}</span>
                        <sl-icon name="${this.isFoldersExpanded ? 'chevron-up' : 'chevron-down'}" style="font-size: 0.8rem; opacity: 0.5;"></sl-icon>
                    </div>
                </div>
        `;

        if (this.isFoldersExpanded) {
            content += `
                <div class="device-folders-list">
                    ${folders.length === 0 ? `<div style="font-size: 0.8rem; opacity: 0.5; padding: 0.5rem;">${t('basket.device.no_folders_found')}</div>` : ''}
                    ${folders.map(f => `
                        <div class="folder-item ${f.isManaged ? 'folder-managed' : 'folder-protected'}">
                            <sl-icon name="${f.isManaged ? 'unlock' : 'shield-lock'}" class="folder-icon"></sl-icon>
                            <span class="folder-name" title="${escapeAttr(f.name)}">${escapeAttr(f.name)}</span>
                            <span class="folder-status">${f.isManaged ? t('basket.device.managed') : t('basket.device.protected')}</span>
                        </div>
                    `).join('')}
                </div>
            `;
        }

        // Show dirty manifest banner if flagged
        if (this.isDirtyManifest) {
            content += `
                <div class="dirty-manifest-banner" id="open-repair-btn" title="${t('basket.manifest.open_repair')}"
                    role="button" tabindex="0" aria-label="${t('basket.manifest.open_repair')}">
                    <sl-icon name="exclamation-triangle-fill"></sl-icon>
                    <div class="dirty-manifest-banner-text">
                        <strong>${t('basket.manifest.dirty')}</strong>
                        ${t('basket.manifest.interrupted')}
                    </div>
                    <sl-icon name="chevron-right" style="opacity: 0.5;"></sl-icon>
                </div>
            `;
        }

        content += `</div>`;
        return content;
    }

    private renderStatusZone(): string {
        // The mixed-server note was removed (2026-06-09): the per-server section
        // labels, lock placeholder, and locked-item tooltip now convey that other
        // servers' items are read-only, so the banner is redundant and the freed
        // space goes to the basket list (AC36).

        // Collapse the dirty banner entirely when clean; the footer's flex gap
        // closes the space. The banner fades in on appear.
        const dirtyBanner = basketStore.isDirty()
            ? `
                <div class="sync-proposed-banner">
                    <sl-icon name="arrow-repeat"></sl-icon>
                    <span>${t('basket.sync.proposed')}</span>
                </div>`
            : '';

        if (!dirtyBanner) return '';
        return `<div class="basket-status-zone">${dirtyBanner}</div>`;
    }

    private updateDeviceLockState(): void {
        const libraryContent = document.getElementById('library-content');
        if (libraryContent) {
            libraryContent.classList.toggle('device-locked', this.selectedDevicePath === null);
        }
    }

    private renderLockedBasket(): void {
        this.container.innerHTML = `
            <div class="basket-header">
                <h2>${t('basket.title')}</h2>
                <sl-badge variant="neutral" pill>0</sl-badge>
            </div>
            <div class="basket-placeholder">
                <sl-icon name="usb-drive" style="font-size: 2rem; opacity: 0.5;"></sl-icon>
                <p style="color: var(--ink-dim);">${t('basket.select_device')}</p>
            </div>
            <div class="basket-footer">
                ${this.renderDestinationChooserHost()}
                ${this.renderDeviceFolders()}
            </div>
            <div class="basket-actions">
                <sl-button id="start-sync-btn" variant="primary" style="width: 100%;" disabled>
                    <sl-icon slot="prefix" name="box-arrow-in-down"></sl-icon>
                    ${t('basket.actions.start_sync')}
                </sl-button>
            </div>
        `;
        this.updateDeviceLockState();
        this.mountDestinationHub();
        this.bindDeviceHubEvents();
        this.container.querySelector('#device-folders-toggle')?.addEventListener('click', () => {
            this.isFoldersExpanded = !this.isFoldersExpanded;
            this.render();
        });
        this.container.querySelector('#init-device-btn')?.addEventListener('click', () => this.openInitDeviceModal());
    }

    private motionDevicePath: string | null | undefined;

    public render() {
        if (this.isDestroyed) return;
        this.artwork?.disconnect();
        const sameDevice = this.motionDevicePath === this.selectedDevicePath;
        const active = document.activeElement as HTMLElement | null;
        const removalControls = Array.from(this.container.querySelectorAll<HTMLElement>('.remove-item-btn'));
        const focusedRemovalIndex = sameDevice && active ? removalControls.indexOf(active) : -1;
        const focusedRemovalId = focusedRemovalIndex >= 0 ? active?.dataset.id : undefined;
        const before = sameDevice ? captureBasketMotion(this.container) : undefined;
        const listScrollTop = sameDevice
            ? this.container.querySelector<HTMLElement>('.basket-items-list')?.scrollTop
            : undefined;
        const panelScrollTop = this.container.scrollTop;
        this.renderContent();
        if (sameDevice) {
            // Restore the viewport before entry animations measure the replacement rows.
            // Native scrollTop assignment clamps offsets when the content gets shorter.
            const list = this.container.querySelector<HTMLElement>('.basket-items-list');
            if (list && listScrollTop !== undefined) list.scrollTop = listScrollTop;
            this.container.scrollTop = panelScrollTop;
        }
        this.motionDevicePath = this.selectedDevicePath;
        if (before) animateBasketUpdate(this.container, before);
        if (focusedRemovalIndex >= 0) {
            const controls = Array.from(this.container.querySelectorAll<HTMLElement>('.remove-item-btn'));
            const target = controls.find(control => control.dataset.id === focusedRemovalId)
                ?? controls[Math.min(focusedRemovalIndex, controls.length - 1)]
                ?? this.container.querySelector<HTMLElement>('.basket-placeholder');
            if (target) {
                if (target.classList.contains('basket-placeholder')) target.tabIndex = -1;
                // New Shoelace controls render their internal button asynchronously.
                // Never take focus back from a user who has already moved elsewhere.
                void Promise.resolve((target as HTMLElement & { updateComplete?: Promise<boolean> }).updateComplete).then(() => {
                    if (target.isConnected && (document.activeElement === document.body || document.activeElement === this.container)) {
                        target.focus({ preventScroll: true });
                    }
                });
            }
        }
    }

    private renderContent() {
        if (this.isDestroyed) return;
        const active = document.activeElement as HTMLElement | null;
        this.focusedDestinationKey = active?.dataset.destinationKey;
        if (this.isSyncing && this.syncMonitoringUnavailable) {
            this.updateDeviceLockState();
            this.renderSyncUnavailable();
            return;
        }
        if (this.showSyncComplete) {
            this.updateDeviceLockState();
            this.renderSyncComplete();
            return;
        }
        if (this.syncErrorMessages) {
            this.updateDeviceLockState();
            this.renderSyncError(this.syncErrorMessages);
            return;
        }
        if (this.isSyncing && this.currentOperation) {
            this.updateDeviceLockState();
            this.renderSyncProgress();
            return;
        }
        if (this.isSyncing) {
            this.updateDeviceLockState();
            this.container.innerHTML = `
                <div class="basket-header"><h2>${t('basket.sync.starting')}</h2></div>
                <div class="sync-progress-panel" aria-live="polite" aria-label="${t('basket.sync.progress')}">
                    <sl-spinner style="font-size: 2rem;"></sl-spinner>
                </div>
                <div class="basket-footer">
                    <sl-button id="cancel-sync-btn" variant="default" style="width: 100%;"
                               ${this.isCancelling ? 'loading disabled' : ''}>
                        <sl-icon slot="prefix" name="x-circle"></sl-icon>
                        ${this.isCancelling ? t('basket.sync.cancelling') : t('basket.actions.cancel_sync')}
                    </sl-button>
                </div>
            `;
            this.container.querySelector('#cancel-sync-btn')?.addEventListener('click', () => {
                this.handleCancelSync();
            });
            return;
        }

        // Locked state: no device selected (includes all-disconnected case) → show placeholder
        if (this.selectedDevicePath === null) {
            this.renderLockedBasket();
            return;
        }

        this.updateDeviceLockState();

        const items = basketStore.getItems();

        if (items.length === 0) {
            this.container.innerHTML = `
                <div class="basket-header">
                    <h2>${t('basket.title')}</h2>
                    <sl-badge variant="neutral" pill>0</sl-badge>
                </div>
                <div class="basket-placeholder">
                    <sl-icon name="basket" style="font-size: 2rem; opacity: 0.5;"></sl-icon>
                <p style="color: var(--ink-dim);">${t('basket.empty')}</p>
                </div>
            <div class="basket-footer">
                     ${this.renderDestinationChooserHost()}
                     ${this.renderAutoFillControls()}
                    ${this.renderStatusZone()}
                    ${this.renderDeviceFolders()}
                </div>
                <div class="basket-actions">
                    <sl-button id="start-sync-btn" variant="primary" style="width: 100%;" ${(!basketStore.isDirty() && !this.anyAutoFillEnabled() && !this.currentDevice?.rockbox?.enabled && !this.currentDevice?.rockbox?.importRatings && !((this.currentDevice?.syncedItemCount ?? this.currentDevice?.synced_items?.length ?? 0) > 0)) || !this.selectedDevicePath ? 'disabled' : ''}>
                        <sl-icon slot="prefix" name="box-arrow-in-down"></sl-icon>
                        ${t('basket.actions.start_sync')}
                    </sl-button>
                </div>
            `;

            this.container.querySelector('#device-folders-toggle')?.addEventListener('click', () => {
                this.isFoldersExpanded = !this.isFoldersExpanded;
                this.render();
            });
            this.container.querySelector('#open-repair-btn')?.addEventListener('click', () => this.openRepairModal());
            this.container.querySelector('#init-device-btn')?.addEventListener('click', () => this.openInitDeviceModal());
            this.container.querySelector('#start-sync-btn')?.addEventListener('click', () => this.handleStartSync());
            this.bindAutoFillEvents();
            this.bindDeviceHubEvents();
            this.mountDestinationHub();
            return;
        }

        const totalTracks = items.reduce((sum, item) => sum + item.childCount, 0);
        const totalSize = this.plannedManualSize();
        const totalSizeBytes = totalSize.selectedBytes;
        const capacity = this.selectedCapacity();
        const isOverLimit = false; // Preparation resolves reusable files and exact transfer policy before admission.
        const overAmount = capacity?.overBytes ?? 0;

        this.container.innerHTML = `
            <div class="basket-header">
                <h2>${t('basket.title')}</h2>
                <sl-badge variant="primary" pill>${items.length}</sl-badge>
                ${this.supportsPlaylistWrite ? `
                    <sl-icon-button
                        id="save-as-playlist-btn"
                        name="collection-play"
                        label="${t('basket.actions.save_as_playlist')}"
                        style="font-size: 1.1rem; margin-left: auto;">
                    </sl-icon-button>
                ` : ''}
            </div>

            <div class="basket-items-list">
                ${this.renderItemsList(items)}
            </div>

            <div class="basket-footer">
                 ${this.renderDestinationChooserHost()}
                 <div class="basket-summary">
                    <span>${t('basket.summary.tracks_size', { count: totalTracks, size: displaySelectionSize(totalSize) })}</span>
                </div>
                ${renderSizeReserve(totalSize)}
                ${this.currentDevice?.plannedBitrateKbps ? `<p style="font-size:0.75rem;color:var(--ink-dim)">${t('device.scan.estimate')}</p>` : ''}
                ${renderCapacityBar(this.storageInfo, totalSizeBytes, this.currentDevice?.syncedByteTotals ?? this.currentDevice?.synced_items ?? [], totalSize)}
                ${this.renderAutoFillControls()}
                ${this.renderStatusZone()}
                ${this.renderDeviceFolders()}
            </div>
            <div class="basket-actions">
                ${isOverLimit ? `
                    <sl-button variant="danger" style="width: 100%;" disabled>
                        <sl-icon slot="prefix" name="exclamation-triangle"></sl-icon>
                        ${t('basket.actions.remove_to_fit', { size: formatSize(overAmount) })}
                    </sl-button>
                ` : this.isDirtyManifest ? `
                    <sl-button variant="warning" style="width: 100%;" disabled>
                        <sl-icon slot="prefix" name="exclamation-triangle"></sl-icon>
                        ${t('basket.actions.repair_manifest_first')}
                    </sl-button>
                ` : `
                    <sl-button-group style="width: 100%;">
                        <sl-button id="start-sync-btn" variant="primary" style="flex: 1;"
                                   ${!this.selectedDevicePath ? 'disabled' : this.isSyncing ? 'loading disabled' : ''}>
                            <sl-icon slot="prefix" name="box-arrow-in-down"></sl-icon>
                            ${this.isSyncing ? t('basket.sync.syncing') : t('basket.actions.start_sync')}
                        </sl-button>
                        <sl-dropdown id="sync-mode-dropdown" placement="bottom-end" ${!this.selectedDevicePath || this.isSyncing ? 'disabled' : ''}>
                            <sl-button slot="trigger" variant="primary" caret ${!this.selectedDevicePath || this.isSyncing ? 'disabled' : ''}><span class="sr-only">${t('basket.actions.sync_options')}</span></sl-button>
                            <sl-menu>
                                <sl-menu-item id="force-sync-item">
                                    <sl-icon slot="prefix" name="arrow-repeat"></sl-icon>
                                    ${t('basket.actions.force_sync')}
                                </sl-menu-item>
                            </sl-menu>
                        </sl-dropdown>
                    </sl-button-group>
                `}
                <sl-button variant="text" size="small" class="clear-basket-btn" style="width: 100%;">
                    ${t('basket.actions.clear_all')}
                </sl-button>
            </div>
        `;

        // Load basket item images asynchronously
        this.mountDestinationHub();
        this.loadBasketImages();

        // Bind events
        this.container.querySelectorAll('.remove-item-btn').forEach(btn => {
            btn.addEventListener('click', (e) => {
                if (!basketStore.admitPhysicalTargetMutation()) return;
                const id = (e.currentTarget as HTMLElement).getAttribute('data-id');
                if (!id) return;
                if (isAutoFillSlotId(id)) {
                    // Removing a slot card disables auto-fill for THAT server only. The remove
                    // control is hidden for non-selected (locked) slots, so this is always the
                    // selected server's pipeline. Persist disabled state via setPipeline.
                    const item = basketStore.getItems().find(i => i.id === id);
                    const serverId = item?.serverId;
                    if (serverId) {
                        const pipeline = this.autoFillPipelines.get(serverId) ?? defaultLegacyPipeline();
                        void this.persistPipeline(serverId, { ...pipeline, enabled: false });
                    } else {
                        basketStore.removeAutoFillSlot(id);
                        this.render();
                    }
                    return;
                }
                basketStore.remove(id);
            });
        });

        this.container.querySelector('.clear-basket-btn')?.addEventListener('click', () => {
            this.confirmClearAll();
        });

        this.container.querySelector('#save-as-playlist-btn')?.addEventListener('click', () => {
            this.handleSaveAsPlaylist();
        });

        this.container.querySelector('#start-sync-btn')?.addEventListener('click', () => {
            this.handleStartSync();
        });

        this.container.querySelector('#force-sync-item')?.addEventListener('click', () => {
            this.forceSyncMode = true;
            this.handleStartSync();
        });

        this.container.querySelector('#device-folders-toggle')?.addEventListener('click', () => {
            this.isFoldersExpanded = !this.isFoldersExpanded;
            this.render();
        });
        this.container.querySelector('#open-repair-btn')?.addEventListener('click', () => this.openRepairModal());
        this.container.querySelector('#init-device-btn')?.addEventListener('click', () => this.openInitDeviceModal());
        this.bindAutoFillEvents();
        this.bindDeviceHubEvents();
    }

    private openRepairModal() {
        const modal = new RepairModal(this.container, () => {
            this.isDirtyManifest = false;
            this.refreshAndRender();
        });
        modal.open();
    }

    private openInitDeviceModal() {
        const modal = new InitDeviceModal(this.container, () => {
            this.refreshAndRender();
        });
        modal.open(this.pendingDeviceFriendlyName);
    }

    private async handleStartSync() {
        if (this.isSyncing) return;

        // Disable the button immediately so a second click can't slip through
        // while the async daemon-state check or delta calculation is in flight.
        this.isSyncing = true;
        this.isCancelling = false;
        this.showSyncComplete = false;
        this.syncErrorMessages = null;
        this.currentOperation = null;
        this.currentOperationId = null;
        this.etaText = t('basket.sync.calculating');
        this.render();

        // Check daemon for a sync started outside this window (e.g. auto-sync on connect).
        // If one is already running, attach to it instead of starting a new one.
        try {
            if (await this.attachToRunningSync(true)) return;
        } catch {
            // Ignore — if daemon state can't be fetched, let the sync attempt proceed and
            // the server-side guard will reject it if a concurrent sync is truly running.
        }

        // Resolve output sizes before assigning any Auto-Fill ceiling. A coarse
        // source/container estimate must not silently leave the device empty.
        try {
            await this.refreshCapacityEstimate(true);
        } catch (error) {
            console.warn('[Basket] Estimate unavailable; preparation will resolve capacity:', error);
        }
        const currentItems = basketStore.getItems();

        // Detect and extract the auto-fill slots (one per server — Story 12.6).
        const autoFillSlots = currentItems.filter(i => isAutoFillSlotId(i.id));
        const manualIds = currentItems.filter(i => !isAutoFillSlotId(i.id)).map(i => i.id);

        // Take snapshot for race-safe dirty reset (exclude virtual slots — they won't appear in manifest)
        this.syncSnapshotIds = [...manualIds].sort();

        // Build delta request params. Each item carries its originating serverId so
        // the daemon can route the download to the correct provider (AC27).
        // Preparation resolves the current selections and auto-fill sources afresh.
        // Library change events must not become manual selections: a Subsonic
        // fallback can report thousands of unrelated songs and bypass auto-fill.
        const syncItems = currentItems.filter(it => !isAutoFillSlotId(it.id)).map(it => ({
            id: it.id,
            serverId: it.serverId ?? this.currentServerId ?? undefined,
        }));
        const deltaParams: Record<string, unknown> = {
            itemIds: syncItems,
            basketItems: currentItems.filter(i => !isAutoFillSlotId(i.id)),
        };
        if (autoFillSlots.length > 0) {
            // Story 12.6 (AC14): emit an array of per-server auto-fill descriptors targeting the
            // shipped Story 12.3 `parse_auto_fill_descriptors` contract. Budget is fresh from
            // current storage state (each slot's recorded sizeBytes may be stale).
            // If metadata could not be refreshed, let preparation derive the
            // ceiling from expanded tracks rather than cap it with a coarse UI guess.
            const authoritative = this.estimateCache.get(this.capacityRevision())
                || this.preparedCapacity?.key === this.capacityRevision();
            const availableBytes = authoritative ? this.selectedCapacity()?.autofillCapacityBytes : undefined;
            deltaParams.autoFill = autoFillSlots.map(slot => {
                const serverId = slot.serverId ?? this.currentServerId ?? undefined;
                const pipeline = slot.serverId ? this.autoFillPipelines.get(slot.serverId) : undefined;
                const ceiling = pipeline?.budget.maxBytes;
                const maxBytes = availableBytes === undefined ? ceiling
                    : Math.min(ceiling ?? availableBytes, availableBytes);
                // This server's manual ids being synced — the per-server exclude set (the daemon's
                // manual-wins dedup is the safety net).
                const excludeItemIds = serverId
                    ? basketStore.getManualItemIdsForServer(serverId)
                    : manualIds;
                return { serverId, maxBytes, enabled: true, excludeItemIds };
            });
        }

        let pendingPlanId: string | null = null;
        const force = this.forceSyncMode;
        deltaParams.force = force;
        try {
            const delta = await rpcCall('sync_prepare', deltaParams);
            pendingPlanId = (delta as any).planId as string;
            if (typeof delta.selectedBytes === 'number') {
                this.preparedCapacity = { key: this.capacityRevision(), size: selectionSize(delta.selectedBytes, delta.selectedExpectedBytes, delta.selectedReserveBytes) };
                this.render();
            }
            if (typeof delta.availableBytes === 'number' && delta.totalBytes > delta.availableBytes
                && !await this.confirmEstimatedCapacity(delta.totalBytes, delta.availableBytes)) {
                await rpcCall('sync_plan_discard', { planId: pendingPlanId });
                pendingPlanId = null;
                this.isSyncing = false;
                this.render();
                return;
            }
            if ((delta as any).blockedCount > 0 && !await this.confirmBlockedPlan(pendingPlanId, (delta as any).blockedCount)) {
                this.stopPolling();
                this.isSyncing = false;
                this.currentOperationId = null;
                this.currentOperation = null;
                this.render();
                return;
            }
            const rawCleanupCount = (delta as any)?.destructiveCleanupCount;
            const deleteCount = typeof rawCleanupCount === 'number'
                ? rawCleanupCount
                : Array.isArray((delta as any)?.deletes) ? (delta as any).deletes.length : 0;
            const rawThreshold = (delta as any)?.destructiveCleanupThreshold;
            const destructiveThreshold = typeof rawThreshold === 'number' ? rawThreshold : Number.POSITIVE_INFINITY;
            const changeReasons = this.changeReasonSummary(delta);
            const confirmDestructiveCleanup = deleteCount > destructiveThreshold
                ? await this.confirmDestructiveCleanup(deleteCount, changeReasons)
                : false;
            if (deleteCount > destructiveThreshold && !confirmDestructiveCleanup) {
                this.stopPolling();
                this.isSyncing = false;
                this.currentOperationId = null;
                this.currentOperation = null;
                this.etaText = '';
                this.render();
                return;
            }
            this.forceSyncMode = false;
            const result = await rpcCall('sync_execute', { planId: pendingPlanId, confirmDestructiveCleanup, force });
            pendingPlanId = null;
            this.currentOperationId = result.operationId as string;

            this.startPolling();
        } catch (err) {
            if (
                (err as Error).message === 'A sync operation is already in progress'
                && await this.attachToRunningSync()
            ) {
                return;
            }
            this.stopPolling();
            this.isSyncing = false;
            this.currentOperationId = null;
            this.currentOperation = null;
            if (this.isCancelling && (err as Error).message === 'Sync cancelled') {
                this.handleSyncCancelled();
                return;
            }
            this.showError(t('basket.sync.failed_to_start', { message: (err as Error).message }));
        } finally {
            if (pendingPlanId) {
                await rpcCall('sync_plan_discard', { planId: pendingPlanId }).catch(() => {});
            }
        }
    }

    private async attachToRunningSync(logSyncStart = false): Promise<boolean> {
        while (!this.isDestroyed) {
            let daemonState: any;
            try {
                daemonState = await rpcCall('get_daemon_state', logSyncStart ? { syncStart: true } : undefined) as any;
                logSyncStart = false;
            } catch {
                return false;
            }
            const activeOpId = daemonState?.activeOperationId as string | null;
            if (activeOpId) {
                this.currentOperationId = activeOpId;
                this.startPolling();
                return true;
            }
            if (daemonState?.syncPipelineActive !== true) return false;
            await new Promise(resolve => window.setTimeout(resolve, 500));
        }
        return false;
    }

    private changeReasonSummary(delta: unknown): Array<{ reason: string; count: number }> {
        const raw = (delta as any)?.changeReasons;
        if (!Array.isArray(raw)) return [];
        return raw
            .map((entry) => ({
                reason: typeof entry?.reason === 'string' ? entry.reason : '',
                count: typeof entry?.count === 'number' ? entry.count : 0,
            }))
            .filter((entry) => entry.reason && entry.count > 0);
    }

    private confirmEstimatedCapacity(required: number, available: number): Promise<boolean> {
        return new Promise(resolve => {
            const dialog = document.createElement('sl-dialog') as any;
            dialog.label = t('device.scan.capacityTitle');
            dialog.innerHTML = `<p>${t('device.scan.capacityWarning', { required: formatSize(required), available: formatSize(available) })}</p>
                <sl-button slot="footer" id="capacity-cancel">${t('device.scan.cancel')}</sl-button>
                <sl-button slot="footer" id="capacity-continue" variant="primary">${t('basket.actions.start_sync')}</sl-button>`;
            let accepted = false;
            dialog.querySelector('#capacity-cancel')?.addEventListener('click', () => dialog.hide());
            dialog.querySelector('#capacity-continue')?.addEventListener('click', () => { accepted = true; dialog.hide(); });
            dialog.addEventListener('sl-after-hide', () => { dialog.remove(); resolve(accepted); });
            document.body.appendChild(dialog); dialog.show();
        });
    }

    private confirmDestructiveCleanup(
        count: number,
        reasons: Array<{ reason: string; count: number }> = [],
    ): Promise<boolean> {
        return new Promise((resolve) => {
            const dialog = document.createElement('sl-dialog') as any;
            const reasonList = reasons.length > 0
                ? `<p><strong>${t('basket.confirm.reason_summary')}</strong></p>
                <ul class="cleanup-reasons">${reasons.map((entry) => `
                    <li><strong>${entry.count}</strong> ${escapeAttr(entry.reason)}</li>
                `).join('')}</ul>`
                : '';
            dialog.innerHTML = `
                <p>${t('basket.confirm.remove_managed_files', { count })}</p>
                ${reasonList}
                <sl-button slot="footer" variant="default" id="cleanup-cancel">${t('basket.actions.cancel')}</sl-button>
                <sl-button slot="footer" variant="danger" id="cleanup-confirm">${t('basket.actions.start_sync')}</sl-button>
            `;
            document.body.appendChild(dialog);
            let confirmed = false;
            dialog.querySelector('#cleanup-cancel')?.addEventListener('click', () => dialog.hide());
            dialog.querySelector('#cleanup-confirm')?.addEventListener('click', () => {
                confirmed = true;
                dialog.hide();
            });
            dialog.addEventListener('sl-after-hide', () => {
                dialog.remove();
                resolve(confirmed);
            }, { once: true });
            customElements.whenDefined('sl-dialog').then(() => dialog.show());
        });
    }

    private startPolling() {
        this.stopPolling();
        const operationId = this.currentOperationId;
        if (this.isDestroyed || !operationId) return;
        const revision = this.syncPollRevision;
        const current = () => !this.isDestroyed && revision === this.syncPollRevision && operationId === this.currentOperationId;
        if (!this.syncMonitoringUnavailable) this.announceSync('');
        let consecutiveFailures = 0;
        let nextAttemptAt = 0;
        let inFlight = false;
        const checkStatus = async (immediate = false) => {
            if (!current()) {
                if (revision === this.syncPollRevision) this.stopPolling();
                return;
            }
            if (inFlight || (!immediate && performance.now() < nextAttemptAt)) return;
            inFlight = true;
            try {
                const op = await rpcCall('sync_get_operation_status', { operationId }) as SyncOperation;
                if (!current()) return;
                consecutiveFailures = 0;
                nextAttemptAt = 0;
                const recovered = this.syncMonitoringUnavailable;
                this.syncMonitoringUnavailable = false;
                this.currentOperation = op;
                if (op.status === 'complete') {
                    this.stopPolling();
                    await this.handleSyncComplete();
                } else if (op.status === 'failed') {
                    this.stopPolling();
                    this.handleSyncFailed(op);
                } else if (op.status === 'cancelled') {
                    this.stopPolling();
                    this.handleSyncCancelled();
                } else {
                    this.renderSyncProgress();
                    if (recovered) this.announceSync(t('basket.sync.status_restored'));
                }
            } catch (err) {
                if (!current()) return;
                console.error('[Sync] Progress poll failed:', err);
                consecutiveFailures++;
                if (consecutiveFailures >= 3 || this.syncMonitoringUnavailable) {
                    const retryDelay = Math.min(2000 * 2 ** Math.min(Math.max(consecutiveFailures - 3, 0), 4), 30000);
                    nextAttemptAt = performance.now() + retryDelay;
                    // A lost connection is not evidence that device writes stopped.
                    this.syncMonitoringUnavailable = true;
                    this.render();
                    const retry = this.container.querySelector('#sync-status-retry') as any;
                    if (retry) {
                        retry.removeAttribute('aria-busy');
                        retry.removeAttribute('aria-disabled');
                        retry.textContent = t('basket.sync.check_status');
                    }
                    this.announceSync(t('basket.sync.status_unavailable_help'));
                }
            } finally {
                inFlight = false;
            }
        };
        this.requestSyncStatusCheck = () => checkStatus(true);
        this.pollingInterval = window.setInterval(() => checkStatus(), 500);
    }

    private stopPolling() {
        this.syncPollRevision = (this.syncPollRevision ?? 0) + 1;
        this.requestSyncStatusCheck = null;
        if (this.pollingInterval !== null) {
            clearInterval(this.pollingInterval);
            this.pollingInterval = null;
        }
    }

    private computeEta(op: SyncOperation): string {
        if (op.totalBytes <= 0 || op.bytesTransferred <= 0) return t('basket.sync.calculating');

        const elapsedSeconds = (Date.now() - new Date(op.startedAt).getTime()) / 1000;
        if (elapsedSeconds <= 0 || isNaN(elapsedSeconds)) return t('basket.sync.calculating');

        const totalRate = op.bytesTransferred / elapsedSeconds;
        if (totalRate <= 0) return t('basket.sync.calculating');

        const remaining = Math.max(0, op.totalBytes - op.bytesTransferred);
        if (remaining <= 0) return t('basket.sync.almost_done');

        const etaSeconds = remaining / totalRate;

        if (etaSeconds < 10) return t('basket.sync.almost_done');
        if (etaSeconds < 60) return t('basket.sync.seconds_left', { count: Math.round(etaSeconds) });
        const totalMinutes = Math.round(etaSeconds / 60);
        if (etaSeconds >= 3600) {
            const hours = Math.floor(totalMinutes / 60);
            const minutes = totalMinutes % 60;
            if (minutes === 0) return t('basket.sync.hours_left', { hours });
            return t('basket.sync.hours_minutes_left', {
                hours,
                minutes,
            });
        }
        return t('basket.sync.minutes_left', { count: totalMinutes });
    }

    private async confirmBlockedPlan(planId: string, total: number): Promise<boolean> {
        const first = await rpcCall('sync_plan_details', { planId, offset: 0 }) as { items: Array<{ name?: string; reason?: string; reasonCode?: string }>; nextOffset: number | null };
        return this.confirmBlockedMedia(first.items, { planId, total, nextOffset: first.nextOffset });
    }

    private confirmBlockedMedia(
        blocked: Array<{ name?: string; reason?: string; reasonCode?: string }>,
        page?: { planId: string; total: number; nextOffset: number | null },
    ): Promise<boolean> {
        return new Promise((resolve) => {
            const dialog = document.createElement('sl-dialog') as any;
            dialog.label = t('basket.sync.compatibility_title');
            const reasonKeys: Record<string, string> = {
                'incompatible-direct-format': 'basket.sync.reason.incompatible_direct',
                'provider-auth': 'basket.sync.reason.provider_auth',
                'remote-item-missing': 'basket.sync.reason.remote_missing',
                'direct-media-unavailable': 'basket.sync.reason.direct_unavailable',
                'server-unavailable': 'basket.sync.reason.server_unavailable',
            };
            const reason = (item: { reason?: string; reasonCode?: string }): string => {
                const key = item.reasonCode ? reasonKeys[item.reasonCode] : undefined;
                return key ? t(key) : item.reason ?? t('library.books.compatibility_unknown');
            };
            dialog.innerHTML = `
                <p>${t('basket.sync.blocked_help')}</p>
                <p id="blocked-page-count">${blocked.length} / ${page?.total ?? blocked.length}</p>
                <ul id="blocked-page-items">${blocked.map((item) => `<li><strong>${escapeAttr(item.name ?? '')}</strong>: ${escapeAttr(t('library.books.compatibility_blocked'))} — ${escapeAttr(reason(item))}</li>`).join('')}</ul>
                ${page ? '<sl-button id="blocked-previous">←</sl-button><sl-button id="blocked-next">→</sl-button>' : ''}
                <sl-button slot="footer" variant="default" id="blocked-cancel">${t('basket.actions.cancel')}</sl-button>
                <sl-button slot="footer" variant="primary" id="blocked-continue">${t('basket.actions.start_sync')}</sl-button>
            `;
            document.body.appendChild(dialog);
            let proceed = false;
            let closed = false;
            if (page) {
                let offset = 0;
                let nextOffset = page.nextOffset;
                const previousOffsets: number[] = [];
                const previous = dialog.querySelector('#blocked-previous') as any;
                const next = dialog.querySelector('#blocked-next') as any;
                const updateButtons = () => { previous.disabled = previousOffsets.length === 0; next.disabled = nextOffset === null; };
                const loadPage = async (requested: number) => {
                    previous.disabled = next.disabled = true;
                    try {
                        const result = await rpcCall('sync_plan_details', { planId: page.planId, offset: requested }) as { items: typeof blocked; nextOffset: number | null };
                        if (closed) return;
                        offset = requested;
                        nextOffset = result.nextOffset;
                        dialog.querySelector('#blocked-page-items').innerHTML = result.items.map(item => `<li><strong>${escapeAttr(item.name ?? '')}</strong>: ${escapeAttr(reason(item))}</li>`).join('');
                        dialog.querySelector('#blocked-page-count').textContent = `${offset + 1}–${offset + result.items.length} / ${page.total}`;
                        updateButtons();
                    } catch (error) {
                        if (closed) return;
                        closed = true;
                        dialog.hide();
                        this.showError(t('basket.sync.failed_to_start', { message: (error as Error).message }));
                    }
                };
                previous.addEventListener('click', () => { const requested = previousOffsets.pop(); if (requested !== undefined) void loadPage(requested); });
                next.addEventListener('click', () => { if (nextOffset !== null) { previousOffsets.push(offset); void loadPage(nextOffset); } });
                updateButtons();
            }
            dialog.querySelector('#blocked-cancel')?.addEventListener('click', () => { closed = true; dialog.hide(); });
            dialog.querySelector('#blocked-continue')?.addEventListener('click', () => { proceed = true; closed = true; dialog.hide(); });
            dialog.addEventListener('sl-hide', () => { closed = true; });
            dialog.addEventListener('sl-after-hide', () => { closed = true; dialog.remove(); resolve(proceed); }, { once: true });
            customElements.whenDefined('sl-dialog').then(() => { if (!closed) dialog.show(); });
        });
    }

    private formatSyncSpeeds(op: SyncOperation): string {
        const read = op.averageReadingSpeedMbS;
        const write = op.averageWritingSpeedMbS;
        if (read == null || write == null || read <= 0 || write <= 0) return '';
        return t('basket.sync.average_speeds', {
            read: read.toFixed(1),
            write: write.toFixed(1),
        });
    }

    private renderSyncProgress() {
        if (!this.currentOperation || this.isDestroyed) return;
        if (this.syncMonitoringUnavailable) { this.renderSyncUnavailable(); return; }

        const op = this.currentOperation;
        const pct = op.filesTotal > 0
            ? Math.round((op.filesCompleted / op.filesTotal) * 100)
            : 0;
        const currentFileName = op.currentFile
            ? getBasename(op.currentFile)
            : t('basket.sync.preparing');

        this.etaText = this.computeEta(op);
        const speedText = this.formatSyncSpeeds(op);

        // --- Shell: render once, then patch in-place to avoid Shoelace flash ---
        // Guard on #sync-progress-bar (present only in the real progress shell),
        // NOT on .sync-progress-panel — the "Starting" spinner also uses that class
        // and would falsely satisfy the guard, leaving the spinner frozen.
        const hasShell = !!this.container.querySelector('#sync-progress-bar');
        if (!hasShell) {
            const focused = this.container.contains(document.activeElement) ? document.activeElement : null;
            this.container.innerHTML = `
                <div class="basket-header">
                    <h2>${t('basket.sync.syncing_title')}</h2>
                    <sl-badge id="sync-badge" variant="primary" pill>${op.filesCompleted}/${op.filesTotal}</sl-badge>
                </div>
                <div class="sync-progress-panel" aria-live="polite" aria-label="${t('basket.sync.progress')}">
                    <sl-progress-bar id="sync-progress-bar" value="${pct}" style="width: 100%; margin-bottom: 0.75rem;"
                        label="${t('basket.sync.progress_percent', { pct })}"></sl-progress-bar>
                    <div class="sync-current-file">
                        <sl-icon name="arrow-down-circle" style="color: var(--sl-color-primary-600);"></sl-icon>
                        <span id="sync-current-file-name" title="${escapeAttr(op.currentFile || '')}">${escapeAttr(currentFileName)}</span>
                    </div>
                    <div id="sync-file-counter" class="sync-file-counter">${t('basket.sync.file_counter', { completed: op.filesCompleted, total: op.filesTotal })}</div>
                    <div id="sync-eta" class="sync-eta">${escapeAttr(this.etaText)}</div>
                    <div id="sync-speeds" class="sync-speeds">${escapeAttr(speedText)}</div>
                </div>
                <div class="basket-footer">
                    <sl-button id="cancel-sync-btn" variant="default" style="width: 100%;">
                        <sl-icon slot="prefix" name="x-circle"></sl-icon>
                        ${t('basket.actions.cancel_sync')}
                    </sl-button>
                </div>
            `;
            this.container.querySelector('#cancel-sync-btn')?.addEventListener('click', () => {
                this.handleCancelSync();
            });
            this.restoreSyncFocus(focused, '#cancel-sync-btn');
        }

        // --- Patch: update only the leaf values that change each tick ---
        const progressBar = this.container.querySelector('#sync-progress-bar') as any;
        if (progressBar) {
            progressBar.value = pct;
            progressBar.label = t('basket.sync.progress_percent', { pct });
        }

        const badge = this.container.querySelector('#sync-badge');
        if (badge) badge.textContent = `${op.filesCompleted}/${op.filesTotal}`;

        const fileSpan = this.container.querySelector('#sync-current-file-name') as HTMLElement | null;
        if (fileSpan) {
            fileSpan.title = op.currentFile || '';
            fileSpan.textContent = currentFileName;
        }

        const counter = this.container.querySelector('#sync-file-counter');
        if (counter) counter.textContent = t('basket.sync.file_counter', { completed: op.filesCompleted, total: op.filesTotal });

        const eta = this.container.querySelector('#sync-eta');
        if (eta) eta.textContent = this.etaText;

        const speeds = this.container.querySelector('#sync-speeds') as HTMLElement | null;
        if (speeds) speeds.textContent = speedText;

        // Reflect cancelling state on the button without replacing it.
        const cancelBtn = this.container.querySelector('#cancel-sync-btn') as any;
        if (cancelBtn) {
            cancelBtn.loading = this.isCancelling;
            cancelBtn.disabled = this.isCancelling;
            cancelBtn.textContent = this.isCancelling
                ? t('basket.sync.cancelling')
                : t('basket.actions.cancel_sync');
        }
    }

    private renderSyncComplete() {
        const focused = this.container.contains(document.activeElement) ? document.activeElement : null;
        const warnings = this.completedWarnings ?? [];
        const title = t(warnings.length ? 'basket.sync.complete_with_warnings' : 'basket.sync.complete');
        const summary = this.completedFilesCount > 0
            ? t('basket.sync.complete_summary', {
                files: this.completedFilesCount,
                size: formatSize(this.completedBytesCount),
              })
            : '';
        this.container.innerHTML = `
            <div class="basket-header">
                <h2>${t('basket.title')}</h2>
                <sl-badge variant="neutral" pill>0</sl-badge>
            </div>
            <div class="sync-success-panel${warnings.length ? ' sync-details-panel' : ''}">
                <sl-icon name="${warnings.length ? 'exclamation-triangle-fill' : 'check-circle-fill'}"
                    style="font-size: 2.5rem; color: var(${warnings.length ? '--sl-color-warning-600' : '--sl-color-success-600'});"></sl-icon>
                <p class="sync-status-label">${title}</p>
                ${summary ? `<p class="sync-summary-label">${escapeAttr(summary)}</p>` : ''}
                ${warnings.length ? `
                    <sl-icon-button id="sync-select-messages" name="textarea-t" label="${escapeAttr(t('basket.actions.select_all_messages'))}" title="${escapeAttr(t('basket.actions.select_all_messages'))}"></sl-icon-button>
                    <ul class="sync-error-list sync-warning-list" tabindex="0">${warnings.map(message => `<li>${escapeAttr(message)}</li>`).join('')}</ul>` : ''}
            </div>
            <div class="basket-footer">
                <sl-button id="sync-done-btn" variant="primary" style="width: 100%;">
                    <sl-icon slot="prefix" name="check"></sl-icon>
                    ${t('basket.actions.done')}
                </sl-button>
            </div>
        `;

        this.announceSync([title, summary, ...warnings].filter(Boolean).join(' '));
        this.attachSyncMessageSelection();
        this.restoreSyncFocus(focused, '#sync-done-btn');
        this.container.querySelector('#sync-done-btn')?.addEventListener('click', () => {
            this.showSyncComplete = false;
            this.refreshAndRender();
        });
    }

    private renderSyncError(errors: string[]) {
        const focused = this.container.contains(document.activeElement) ? document.activeElement : null;
        const errorList = errors.length > 0
            ? errors.map(msg => `<li>${escapeAttr(msg)}</li>`).join('')
            : `<li>${t('basket.sync.failed_retry')}</li>`;

        this.container.innerHTML = `
            <div class="basket-header">
                <h2>${t('basket.title')}</h2>
            </div>
            <div class="sync-error-panel sync-details-panel">
                <sl-icon name="exclamation-triangle-fill"
                    style="font-size: 2.5rem; color: var(--sl-color-danger-500);"></sl-icon>
                <p class="sync-status-label">${t('basket.sync.failed')}</p>
                <sl-icon-button id="sync-select-messages" name="textarea-t" label="${escapeAttr(t('basket.actions.select_all_messages'))}" title="${escapeAttr(t('basket.actions.select_all_messages'))}"></sl-icon-button>
                <ul class="sync-error-list" tabindex="0">${errorList}</ul>
            </div>
            <div class="basket-footer">
                <sl-button id="sync-retry-btn" variant="primary" style="width: 100%; margin-bottom: 0.5rem;">
                    <sl-icon slot="prefix" name="arrow-repeat"></sl-icon>
                    ${t('basket.actions.retry_sync')}
                </sl-button>
                <sl-button id="sync-dismiss-btn" variant="text" style="width: 100%;">
                    ${t('basket.actions.dismiss')}
                </sl-button>
            </div>
        `;

        this.announceSync([t('basket.sync.failed'), ...errors].join(' '));
        this.attachSyncMessageSelection();
        this.restoreSyncFocus(focused, '#sync-retry-btn');
        this.container.querySelector('#sync-retry-btn')?.addEventListener('click', () => {
            this.syncErrorMessages = null;
            this.handleStartSync();
        });
        this.container.querySelector('#sync-dismiss-btn')?.addEventListener('click', () => {
            this.syncErrorMessages = null;
            this.refreshAndRender();
        });
    }

    private attachSyncMessageSelection() {
        this.container.querySelector('#sync-select-messages')?.addEventListener('click', () => {
            const list = this.container.querySelector<HTMLElement>('.sync-error-list');
            const selection = window.getSelection();
            if (!list || !selection) return;
            list.focus({ preventScroll: true });
            const range = document.createRange();
            range.selectNodeContents(list);
            selection.removeAllRanges();
            selection.addRange(range);
        });
    }

    private async handleSyncComplete() {
        if (this.isDestroyed) return;
        this.isSyncing = false;

        // Capture transfer stats before clearing the operation reference
        this.completedFilesCount = this.currentOperation?.filesCompleted ?? 0;
        this.completedBytesCount = this.currentOperation?.bytesTransferred ?? 0;
        this.completedWarnings = [...(this.currentOperation?.warnings ?? [])];

        // Fetch fresh storage info so capacity bar is accurate immediately after sync
        try {
            this.storageInfo = await rpcCall('device_get_storage_info');
        } catch (err) {
            console.error("Failed to refresh storage info after sync", err);
        }

        this.currentOperationId = null;
        this.currentOperation = null;
        this.showSyncComplete = true;
        this.syncErrorMessages = null;
        this.syncPreviewCleanupDevicePath = null;
        this.etaText = t('basket.sync.calculating');
        // Reset dirty if current items match snapshot (no mid-sync changes)
        const currentIds = basketStore.getItems().filter(i => !isAutoFillSlotId(i.id)).map(i => i.id).sort();
        if (JSON.stringify(currentIds) === JSON.stringify(this.syncSnapshotIds)) {
            console.log("Sync complete, basket unchanged during sync. Resetting dirty flag.");
            basketStore.resetDirty();
        } else {
            console.log("Sync complete, but basket changed during sync. Keeping dirty flag.");
        }

        this.renderSyncComplete();
    }

    private handleSyncFailed(operation: SyncOperation) {
        if (this.isDestroyed) return;
        this.isSyncing = false;
        this.isCancelling = false;
        this.currentOperationId = null;
        this.currentOperation = null;
        this.showSyncComplete = false;
        this.etaText = t('basket.sync.calculating');
        this.syncErrorMessages = operation.errors.length > 0
            ? operation.errors.map(e => {
                const target = e.filename || e.jellyfinId || t('basket.sync.unknown_file');
                const message = e.errorMessage || t('basket.sync.unknown_file_error');
                return `${target}: ${message}`;
            })
            : [t('basket.sync.failed_retry')];
        this.renderSyncError(this.syncErrorMessages);
    }

    private showError(message: string) {
        this.isSyncing = false;
        this.currentOperation = null;
        this.currentOperationId = null;
        this.showSyncComplete = false;
        this.syncErrorMessages = [message];
        this.renderSyncError(this.syncErrorMessages);
    }

    private itemTypeLabel(type: string): string {
        if (type === 'BookAuthor') return t('basket.item.type.book_author');
        if (type === 'Book') return t('basket.item.type.book');
        if (type === 'BookPart') return t('basket.item.type.book_part');
        if (type === 'PodcastShow') return t('basket.item.type.podcast_show');
        if (type === 'PodcastEpisode') return t('basket.item.type.podcast_episode');
        if (type === 'MusicAlbum' || type === 'FavoriteAlbum') return t('basket.item.type.album');
        if (type === 'Playlist') return t('basket.item.type.playlist');
        if (type === 'FavoriteArtist') return t('basket.item.type.favorites');
        return type;
    }

    private updateServersById(servers: any): void {
        if (!Array.isArray(servers)) return;
        // Story 2.13: key STRICTLY by the PORTABLE serverId. Basket items are
        // tagged with the portable id, and `isItemLocked` compares strings — so
        // a row with no portable id yet cannot be matched to any item anyway.
        // Falling back to the local id would let two rows collide when a portable
        // id of server A happens to equal the local id of server B.
        this.serversById = new Map(
            servers
                .filter((s: any) => typeof s?.serverId === 'string' && s.serverId.length > 0)
                .map((s: any) => [s.serverId, {
                    id: s.id,
                    serverType: s.serverType,
                    username: s.username,
                    url: s.url,
                    name: s.name ?? null,
                    icon: s.icon ?? null,
                    selected: Boolean(s.selected),
                }])
        );
    }

    private serverDisplayIdentity(serverId: string | undefined): { label: string; icon: string; tooltip: string } {
        const s = serverId ? this.serversById.get(serverId) : undefined;
        if (!s) return { label: t('basket.other_server'), icon: 'server', tooltip: t('basket.other_server') };
        const identity = formatServerIdentity(s);
        return { label: identity.label, icon: identity.icon, tooltip: identity.tooltip };
    }

    private serverDisplayLabel(serverId: string | undefined): string {
        return this.serverDisplayIdentity(serverId).label;
    }

    /** Remove control, hidden for locked (non-selected-server) items (AC35). */
    private removeButtonFor(item: BasketItem, id: string): string {
        if (basketStore.isItemLocked(item)) return '';
        return `<sl-icon-button name="x" class="remove-item-btn" data-id="${escapeAttr(id)}" label="${escapeAttr(t('basket.actions.remove_named', { name: item.name }))}"></sl-icon-button>`;
    }

    private lockedCardClass(item: BasketItem): string {
        return basketStore.isItemLocked(item) ? ' basket-item--locked' : '';
    }

    private renderAutoFillSlotCard(item: BasketItem): string {
        // Story 12.6: per-server slot card. Carries the server's icon+name badge and a readout
        // derived locally from the pipeline budget + capacity; non-selected-server slots render
        // read-locked (no remove control via removeButtonFor). Duration is shown only when the
        // pipeline sets a target; the fallback hint appears when a fallback chain is configured.
        const identity = this.serverDisplayIdentity(item.serverId);
        const pipeline = item.serverId ? this.autoFillPipelines.get(item.serverId) : undefined;
        const durationSecs = pipeline?.budget.targetDurationSecs ?? 0;
        const hours = durationSecs > 0 ? durationSecs / 3600 : 0;
        const showFallbackHint = !!pipeline && pipeline.fallback.length > 0;
        const readout = hours > 0
            ? t('basket.autofill.slot_readout_duration', {
                server: identity.label,
                size: formatSize(item.sizeBytes),
                hours: hours.toFixed(hours < 10 ? 1 : 0),
            })
            : t('basket.autofill.slot_readout', { server: identity.label, size: formatSize(item.sizeBytes) });
        return `
            <div class="basket-item-card basket-item-auto-fill-slot${this.lockedCardClass(item)}" data-id="${escapeAttr(item.id)}">
                <div class="basket-item-auto-fill-icon">
                    <sl-icon name="stars"></sl-icon>
                </div>
                <div class="basket-item-info">
                    <div class="basket-item-name">
                        <sl-icon name="${escapeAttr(identity.icon)}" class="basket-item-server-badge" title="${escapeAttr(identity.tooltip)}"></sl-icon>
                        ${t('basket.autofill.slot')}
                    </div>
                    <div class="basket-item-meta">
                        ${escapeAttr(readout)}
                        ${showFallbackHint ? `<span class="auto-fill-fallback-hint">${t('basket.autofill.fallback_hint')}</span>` : ''}
                    </div>
                </div>
                ${this.removeButtonFor(item, item.id)}
            </div>
        `;
    }

    private renderArtistCard(item: BasketItem): string {
        return `
            <div class="basket-item-card basket-item-artist${this.lockedCardClass(item)}" data-id="${escapeAttr(item.id)}">
                <div class="basket-item-artist-icon">
                    <sl-icon name="person-fill"></sl-icon>
                </div>
                <div class="basket-item-info">
                    <div class="basket-item-name">${escapeAttr(item.name)}</div>
                    <div class="basket-item-meta">
                        ${t('basket.item.artist_meta', { count: item.childCount ?? 0, size: displaySelectionSize(this.plannedItemSize(item)) })}
                        ${renderSizeReserve(this.plannedItemSize(item))}
                    </div>
                </div>
                ${this.removeButtonFor(item, item.id)}
            </div>
        `;
    }

    private renderGenreCard(item: BasketItem): string {
        return `
            <div class="basket-item-card basket-item-genre${this.lockedCardClass(item)}" data-id="${escapeAttr(item.id)}">
                <div class="basket-item-genre-icon">
                    <sl-icon name="music-note-beamed"></sl-icon>
                </div>
                <div class="basket-item-info">
                    <div class="basket-item-name">${escapeAttr(item.name)}</div>
                    <div class="basket-item-meta">
                        ${t('basket.item.genre_meta', { count: item.childCount ?? 0, size: displaySelectionSize(this.plannedItemSize(item)) })}
                        ${renderSizeReserve(this.plannedItemSize(item))}
                    </div>
                </div>
                ${this.removeButtonFor(item, item.id)}
            </div>
        `;
    }

    /** Renders the basket items, grouping them by server with a labelled section
     * divider when the basket spans multiple servers (AC36). Single-server baskets
     * render as a flat list (unchanged). Insertion order is preserved for both the
     * server groups and the items within each group. */
    private renderItemsList(items: BasketItem[]): string {
        // Group (and label) by server whenever the basket spans multiple servers OR
        // holds any item from a non-selected server. The per-group label is the sole
        // server indicator, so any foreign-server item must sit under a label. A
        // homogeneous, all-selected-server basket renders as a flat, unlabelled list.
        const shouldGroup =
            basketStore.hasMultipleServers() || items.some(item => basketStore.isItemLocked(item));
        if (!shouldGroup) {
            return items.map(item => this.renderItem(item)).join('');
        }
        const groups: Array<{ serverId: string | undefined; items: BasketItem[] }> = [];
        for (const item of items) {
            let group = groups.find(g => g.serverId === item.serverId);
            if (!group) {
                group = { serverId: item.serverId, items: [] };
                groups.push(group);
            }
            group.items.push(item);
        }
        return groups
            .map(group => {
                const identity = this.serverDisplayIdentity(group.serverId);
                return `
                <div class="basket-server-group-label" title="${escapeAttr(identity.tooltip)}">
                    <sl-icon name="${escapeAttr(identity.icon)}"></sl-icon>
                    <span>${escapeAttr(identity.label)}</span>
                </div>
                ${group.items.map(item => this.renderItem(item)).join('')}
            `;
            })
            .join('');
    }

    private renderItem(item: BasketItem): string {
        if (isAutoFillSlotId(item.id)) {
            return this.renderAutoFillSlotCard(item);
        }
        if (item.type === 'MusicGenre') {
            return this.renderGenreCard(item);
        }
        if (item.type === 'MusicArtist') {
            return this.renderArtistCard(item);
        }
        // Story 12.6 (AC13): individual auto-filled tracks are no longer shown in the basket before
        // sync — the per-server slot card represents the whole fill, so no per-track "Auto" badge or
        // priority-reason tag is rendered.
        return `
            <div class="basket-item-card${this.lockedCardClass(item)}" data-id="${item.id}">
                ${this.basketItemImage(item)}
                <div class="basket-item-info">
                    <div class="basket-item-name">
                        ${escapeAttr(item.name)}
                    </div>
                    <div class="basket-item-meta">
                        ${t('basket.item.meta', { label: this.itemTypeLabel(item.type), count: item.childCount ?? 0, size: displaySelectionSize(this.plannedItemSize(item)) })}
                        ${renderSizeReserve(this.plannedItemSize(item))}
                    </div>
                </div>
                ${this.removeButtonFor(item, item.id)}
            </div>
        `;
    }

    /** Image cell for a track/album basket item. Foreign-server (locked) items
     * can't load their thumbnail from the active provider, so instead of a blank
     * square they get a lock placeholder (and no `data-image-id`, so the async
     * loader skips them). */
    private basketItemImage(item: BasketItem): string {
        if (basketStore.isItemLocked(item)) {
            return `<div class="basket-item-image basket-item-image--locked" title="${escapeAttr(t('basket.locked_hint'))}"><sl-icon name="lock-fill"></sl-icon></div>`;
        }
        return `<div class="basket-item-image" data-image-id="${escapeAttr(item.id)}"></div>`;
    }

    /** Reuse visible artwork across redraws, scoped to the active provider. */
    private loadBasketImages(): void {
        (this.artwork ??= new BasketArtwork(getImageUrl)).mount(this.container, this.currentServerId);
    }

    private async handleCancelSync(): Promise<void> {
        if (this.isCancelling) return;
        this.isCancelling = true;
        this.renderSyncProgress();
        try {
            if (!this.currentOperationId) {
                const state = await rpcCall('get_daemon_state') as any;
                this.currentOperationId = state?.activeOperationId ?? null;
            }

            await rpcCall('sync_cancel', this.currentOperationId
                ? { operationId: this.currentOperationId }
                : {});
        } catch (err) {
            this.isCancelling = false;
            console.error('[Sync] Cancel request failed:', err);
            this.renderSyncProgress();
        }
        // The polling loop will detect the terminal status and call handleSyncCancelled
    }

    private handleSyncCancelled(): void {
        if (this.isDestroyed) return;
        this.isSyncing = false;
        this.isCancelling = false;
        this.currentOperationId = null;
        this.currentOperation = null;
        this.showSyncComplete = false;
        this.syncErrorMessages = null;
        this.etaText = t('basket.sync.calculating');
        this.refreshAndRender();
    }

    private confirmClearAll(): void {
        if (!basketStore.admitPhysicalTargetMutation()) return;
        const count = basketStore.getItems().length;
        if (count === 0) return;
        const dialog = document.createElement('sl-dialog') as any;
        dialog.label = t('basket.actions.clear_all');
        dialog.innerHTML = `
            <p>${t('basket.confirm.clear_all', { count })}</p>
            <sl-button slot="footer" variant="default" id="clear-cancel">${t('basket.actions.cancel')}</sl-button>
            <sl-button slot="footer" variant="danger" id="clear-confirm">${t('basket.actions.clear_all')}</sl-button>
        `;
        document.body.appendChild(dialog);
        dialog.querySelector('#clear-cancel')?.addEventListener('click', () => dialog.hide());
        dialog.querySelector('#clear-confirm')?.addEventListener('click', () => {
            if (!basketStore.admitPhysicalTargetMutation()) {
                dialog.hide();
                return;
            }
            basketStore.clear();
            dialog.hide();
        });
        dialog.addEventListener('sl-after-hide', (event: Event) => {
            if (event.target === dialog) dialog.remove();
        });
        customElements.whenDefined('sl-dialog').then(() => dialog.show());
    }

    private handleSaveAsPlaylist(): void {
        const allItems = basketStore.getItems();
        const hasAutoFill = allItems.some(i => isAutoFillSlotId(i.id));
        // Pre-filter to the selected server (AC34): playlists are server-scoped, so
        // items from other servers are excluded before building the request. This
        // keeps the daemon's cross-server guard (AC33) from ever firing in normal use.
        const selectedItems = allItems.filter(
            i => !isAutoFillSlotId(i.id) && (!i.serverId || i.serverId === this.currentServerId)
        );
        const excludedCount = allItems.filter(
            i => !isAutoFillSlotId(i.id) && i.serverId && i.serverId !== this.currentServerId
        ).length;
        const manualIds = selectedItems.map(i => i.id);

        const crossServerNoticeHtml = excludedCount > 0 ? `
            <sl-alert variant="warning" open style="margin-bottom: 0.75rem;">
                <sl-icon slot="icon" name="exclamation-triangle"></sl-icon>
                ${escapeHtml(t('basket.playlist.cross_server_notice', { server: this.serverDisplayLabel(this.currentServerId ?? undefined) }))}
            </sl-alert>
        ` : '';

        const autoFillNoticeHtml = hasAutoFill ? `
            <sl-alert variant="warning" open style="margin-bottom: 0.75rem;">
                <sl-icon slot="icon" name="exclamation-triangle"></sl-icon>
                ${t('basket.playlist.auto_fill_notice')}
            </sl-alert>
        ` : '';

        const dialog = document.createElement('sl-dialog') as any;
        dialog.label = t('basket.playlist.create_title');
        dialog.innerHTML = `
            ${crossServerNoticeHtml}
            ${autoFillNoticeHtml}
            <div class="playlist-dialog-count" style="margin-bottom: 0.5rem; font-size: 0.85rem; opacity: 0.7;">
                ${t('basket.playlist.item_count', { count: manualIds.length })}
            </div>
            <sl-input
                id="playlist-name-input"
                label="${t('basket.playlist.name_label')}"
                required
                placeholder="${t('basket.playlist.name_placeholder')}"
                autofocus
                clearable>
            </sl-input>
            <sl-alert id="playlist-create-error" variant="danger" closable style="display:none; margin-top: 0.75rem;"></sl-alert>
            <sl-button slot="footer" variant="default" id="playlist-cancel-btn">${t('basket.actions.cancel')}</sl-button>
            <sl-button slot="footer" variant="primary" id="playlist-create-btn">
                ${t('basket.playlist.create_btn')}
            </sl-button>
        `;

        document.body.appendChild(dialog);

        dialog.querySelector('#playlist-cancel-btn')?.addEventListener('click', () => dialog.hide());

        const submit = async () => {
            const createBtn = dialog.querySelector('#playlist-create-btn') as any;
            const errorEl = dialog.querySelector('#playlist-create-error') as HTMLElement | null;
            const nameInput = dialog.querySelector('#playlist-name-input') as any;
            const name = (nameInput?.value ?? '').trim();
            if (createBtn?.loading) return; // guard against double-submit
            if (!name) {
                nameInput.setCustomValidity(t('basket.playlist.name_required'));
                nameInput.reportValidity();
                nameInput.focus();
                return;
            }
            nameInput.setCustomValidity('');

            const showError = (text: string) => {
                if (errorEl) {
                    errorEl.textContent = text;
                    errorEl.style.display = '';
                    (errorEl as any).open = true;
                }
            };

            // Nothing to save if the basket holds only an Auto-Fill slot
            if (manualIds.length === 0) {
                showError(t('basket.playlist.empty_error'));
                return;
            }

            createBtn.loading = true;
            createBtn.disabled = true;
            if (errorEl) errorEl.style.display = 'none';

            try {
                await rpcCall('playlist.create', {
                    name,
                    itemIds: manualIds,
                    // Per-item serverId lets the daemon enforce server scope (AC33).
                    items: selectedItems.map(i => ({ id: i.id, serverId: i.serverId ?? this.currentServerId })),
                });
                invalidatePlaylistsCache();
                dialog.hide();
            } catch (err) {
                const msg = err instanceof Error ? err.message : String(err);
                showError(t('basket.playlist.error', { message: msg }));
            } finally {
                createBtn.loading = false;
                createBtn.disabled = false;
            }
        };

        dialog.querySelector('#playlist-name-input')?.addEventListener('sl-input', () => {
            (dialog.querySelector('#playlist-name-input') as any)?.setCustomValidity('');
        });
        dialog.querySelector('#playlist-create-btn')?.addEventListener('click', submit);
        dialog.querySelector('#playlist-name-input')?.addEventListener('keydown', (e: KeyboardEvent) => {
            if (e.key === 'Enter') {
                e.preventDefault();
                submit();
            }
        });

        dialog.addEventListener('sl-after-hide', (event: Event) => {
            if (event.target === dialog) dialog.remove();
        });

        customElements.whenDefined('sl-dialog').then(() => dialog.show());
    }
}
