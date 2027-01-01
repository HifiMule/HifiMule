# Installed playback checklist — Epic 15 manual release and Epic 16 extension

> The dated results below were recorded with the former Tauri interface (`hifimule-ui`, removed on
> 2027-01-01). They do not certify the current one; its commands are in the
> [Development Guide](./development-guide.md#run-tests).

## Story 16.14 sustained-session contract

Story 16.14 acceptance runs use the frozen version-1 contract in
[`playback-evidence/16-14-soak-contract.md`](playback-evidence/16-14-soak-contract.md).
Create one fail-closed record per package row with `scripts/playback-long-session-evidence.py`;
the current matrix and explicit blockers are indexed in
[`playback-evidence/16-14-evidence-index.md`](playback-evidence/16-14-evidence-index.md).
Earlier deterministic or installed observations are context only and cannot be copied into these rows.

## Current release ownership — 2026-09-19

Story 15.17 owns installed verification of the manual playback release, including Back (15.15) and compact browse navigation (15.16). Story 16.14 later extends the installed matrix to Radio, reporting/preferences, snapshots/exports, adaptive quality and conditional sync protection. Radio features are not prerequisites for 15.17.

Stories 15.1–15.14 are currently marked done. Older in-progress wording below describes the historical verification runs; outstanding checkboxes and deferred issues are not automatically resolved by that status. Packaging must reconcile applicable evidence and defects (including recorded 15.12 R16 and 15.14 R8/R9), resolving release blockers or recording an explicit scoped disposition. No result below is promoted by the planning change.

Use a clean installed package for each row: Windows x64, Linux x64, macOS x64,
and macOS ARM64. Do not count a source-tree run or VM-only ARM64 run as installed
hardware evidence.

Platform signing is optional for the active release process. When every credential
for a platform is absent, record `artifact.signing.status` as `not-configured`,
omit the signing identity, and test the unsigned installer or DMG including the
SmartScreen or Gatekeeper warning/override experience. When signing is configured,
record `passed` plus the verified distribution identity and retain strict
Authenticode or Developer ID/notarization verification. A partial credential set
is invalid and must fail before packaging. This current policy supersedes the
historical mandatory-signing blockers recorded below; those records remain
unchanged as evidence of their original decision.

## Reported smoke evidence

On 2026-09-13, user testing confirmed audible AAC, ALAC, FLAC, M4A, Opus, WAV,
and MP3 playback with the latest changes on Windows, Linux, and macOS. The
explicit three-platform format matrix is recorded in
[`playback-evidence-cross-platform-formats-2026-09-13.json`](playback-evidence-cross-platform-formats-2026-09-13.json).
The report did not include every target's package hash, exact architecture,
provider/server version, loaded native-library paths, high-water measurements,
or every lifecycle scenario below, so it does not by itself complete the full
installed-evidence matrix.

The Windows build also produced a working installation package: installation
completed successfully and the installed application was usable. Together with
the playback report above, this confirms the Windows build → package → install →
playback smoke path.

The Windows x64 identity and native-module evidence is captured in
[`playback-evidence-windows-x64-2026-09-13.json`](playback-evidence-windows-x64-2026-09-13.json):
Windows 11 Professional 10.0.22631 x64, NSIS package SHA-256
`f6fafcbf8950580e9e3b8a4ab295894bbc9896fcc122a151d9935f53ddededd6`, and
all four required FFmpeg DLLs loaded from `%LOCALAPPDATA%\HifiMule`. Fields not
present in the supplied output remain explicitly `unverified` in that record.

A separate manual official-source result is captured in
[`playback-evidence-windows-x64-official-source-2026-09-13.json`](playback-evidence-windows-x64-official-source-2026-09-13.json).
After forcing English MSVC detection with `VSLANG=1033`, generating `.lib`
import libraries from FFmpeg's installed `.def` files, and installing LLVM for
the Clang runtime required by Rust bindgen, the HifiMule build and deployed build
succeeded. Subsequent explicit format reporting confirms AAC, ALAC, FLAC, M4A,
Opus, WAV and MP3 playback on Windows. The new package/runtime identity fields
remain explicitly unverified because they were not included in the report.

## Setup

1. Configure one Jellyfin server and one Subsonic/OpenSubsonic server containing
   WAV, FLAC, ALAC/M4A, MP3, AAC/M4A, Opus, AIF/AIFF, OGG/OGA, and WMA tracks.
2. Record package SHA-256, source revision, OS version/architecture, audio endpoint,
   server brand/version, and whether the machine has any system FFmpeg installed.
3. Start HifiMule and retain only the sanitized `audioRuntime` object returned by
   authenticated `daemon.health`. Never retain the owner token, request headers,
   authenticated URLs, or provider error bodies.

## Evidence collector

Run the collector from the matching source revision while the installed HifiMule
application and daemon are open. The package argument is the installer/package
that was installed; the install root is the application-owned directory that
contains the loaded private FFmpeg libraries. The tool reads the private daemon
descriptor only in memory, redacts home/profile prefixes, rejects secret-like
notes and remote URLs, and never writes the owner token.

macOS/Linux:

```bash
python3 scripts/playback-installed-evidence.py collect \
  --target macos-arm64 \
  --package <path-to-dmg> \
  --install-root /Applications/HifiMule.app \
  --output-device-kind physical \
  --desktop-session "macOS Aqua" \
  --provider-kind jellyfin \
  --provider-version <server-version> \
  --output docs/playback-evidence/macos-arm64.json
```

Windows PowerShell:

```powershell
py -3 scripts/playback-installed-evidence.py collect `
  --target windows-x64 `
  --package <path-to-installer.exe> `
  --install-root "$env:LOCALAPPDATA\HifiMule" `
  --output-device-kind physical `
  --desktop-session "Windows 11 Explorer" `
  --provider-kind jellyfin `
  --provider-version <server-version> `
  --output docs/playback-evidence/windows-x64.json
```

Use `linux-x64`, `macos-x64`, or `macos-arm64` as appropriate. For Linux,
provide the actual application-owned root shown by the installed daemon's
loaded module paths. The collector pauses before destructive scenarios so it
can retain buffer counters before Quit rotates the daemon instance. Relaunch
HifiMule when prompted; the tool reloads the new descriptor automatically.

Validate one result or the complete four-target directory:

```bash
python3 scripts/playback-installed-evidence.py validate docs/playback-evidence/macos-arm64.json
python3 scripts/playback-installed-evidence.py validate docs/playback-evidence
```

The directory validation succeeds only when Windows x64, Linux x64, macOS x64
and macOS ARM64 records are complete and passed. Failed or unavailable checks
remain explicit and keep the command non-zero.

## Required runs

The production policy under test is recorded in `hifimule-daemon/audio-runtime.json`:
64 KiB compressed chunks retained within an 8 MiB compressed window, a 500 ms
PCM target capped at 1 MiB, and a 100 ms startup fill. These are configured
bounds, not substitutes for the per-target observed high-water values below.

- Play every format from each applicable provider; record loading → active and
  audible output, then Pause, Resume, and Stop.
- Pause after measurable progress, quit normally, relaunch, confirm the session
  stays paused, and explicitly Resume from the restored position.
- Start a slow-loading track and immediately Play another track. Confirm only the
  second track becomes audible or publishes metadata.
- Close all UI windows while active, wait, reopen, and confirm playback continued
  without another Play command.
- Remove/invalidate the active endpoint. Confirm silence plus `OUTPUT_LOST`, no
  automatic endpoint migration, then explicitly Resume after selecting a valid
  selected endpoint.
- Quit while playing and while loading. Confirm audio stops before exit, sync
  cancellation is not delayed, no worker remains, and relaunch is paused.
- Repeat rapid replacement and a long/slow stream. Record
  `compressedHighWaterBytes`, `pcmHighWaterSamples`, underrun/timeout outcome,
  process RSS/native heap separately, and cleanup outcome.

## Native-library evidence

Record the actual loaded module paths from the installed daemon process, not only
pkg-config metadata or binary link declarations.

- macOS: `lsof -p <daemon-pid>` and retain only `libavcodec`, `libavformat`,
  `libavutil`, and `libswresample` rows.
- Linux: inspect `/proc/<daemon-pid>/maps` and retain only those four library rows.
- Windows PowerShell: `(Get-Process -Id <daemon-pid>).Modules` filtered to those
  four DLL names.

Each path must resolve inside the installed application/package. Record an
explicit failure if a developer path, Homebrew path, distro FFmpeg, or another
system location is loaded.

## Result record

For each target, save a sanitized JSON record containing: target, OS/architecture,
source revision, package hash, FFmpeg source hash/configuration, actual native
versions and loaded paths, endpoint/backend, provider/version, fixture, observed
transitions, audible outcome, decoded/consumed frames, compressed/PCM high-water,
timeout/underrun result, worker cleanup, and `passed` or `failed`. Keep unavailable
provider/hardware combinations as `unverified`; never infer them from another row.

## AIF, OGG, and WMA validation

The new format matrix must be checked separately on each installed target and
provider. The earlier 2026-09-13 smoke evidence does not cover these additions.

| Container / suffix | Audio variants | Local automated evidence | Installed evidence |
| --- | --- | --- | --- |
| AIF / AIFF | Big-endian PCM 16/24/32-bit | Synthetic decode, finite PCM, full duration, resume, >8 MiB metadata | Pending |
| OGG / OGA | Vorbis and Opus | Synthetic decode, finite PCM, full duration, resume, >8 MiB metadata | Pending |
| WMA / ASF | WMA v1 and v2, unencrypted | Synthetic decode, finite PCM, duration within one codec block, exact resume, >8 MiB metadata | Pending |
| WMA / ASF | WMA Pro and Lossless, unencrypted | Native decoders enabled; fixture validation pending | Pending |

Local evidence uses macOS ARM64 Homebrew FFmpeg 9.0.1 with the required ABI,
through the production bounded reader. It does not prove the reduced runtime
built for Windows/Linux: rebuild those runtimes from the updated manifest and
record configure flags, loaded libraries, and audible playback. No FFmpeg release
or dependency version changed. The native decoders add no external codec libraries.

Include uppercase suffixes, original-versus-alternative selection, restored
position, and long tracks beyond the 8 MiB retained window. Test malformed files
through the existing typed failure path; encrypted/DRM WMA is unsupported.
Fixture provenance and regeneration commands live in
[`generated-audio.source.md`](../hifimule-daemon/tests/fixtures/generated-audio.source.md).

## Story 15.11 full-track preview evidence

Collect fresh installed evidence on Windows x64, Linux x64, macOS x64 and macOS ARM64. Existing playback, output, gain or seek records do not certify Preview. For every row record source revision, installed package hash, OS/architecture, provider/version/format, selected backend/output, saved and returned positions, gain, active pipeline count, compressed/PCM high-water values, local audition disposition and audible outcome.

- Preview from playing and paused main sessions and from no main. Confirm the audition begins at zero while the full main queue/order/occurrence identities remain unchanged.
- Replace A→B→C while provider resolve and decode are delayed. Confirm one preserved main checkpoint, one audible owner, at most two decoder/source slots, and `replaced` outcomes exactly once.
- Exercise natural completion, Return and Stop. Natural completion/Return restore the saved intent subject to output safety; Stop restores the main paused at the saved nonzero cursor. A no-main completion becomes idle and offers no Return.
- Seek the audition forward to its end and confirm it does not auto-return or become `fullyHeard`; then use explicit Return/Stop. Separately verify continuous natural presentation can record `fullyHeard`.
- Inject preview preparation failure and main-return failure. Confirm the main queue/cursor remains recoverable, errors identify Preview versus Return, and no fallback to position zero or another output occurs.
- Remove the output during Preview, reconnect it, and Return. Confirm `resumeInhibited`, a paused restored main and no automatic audio on reconnect. Explicitly select a replacement while paused and verify it does not clear the inhibition implicitly.
- Close/reopen the UI and verify the same daemon audition, status, Return visibility, focus and selection. Quit/crash during loading, active Preview, replacement and return preparation; relaunch must record one `interrupted` outcome and restore main paused or no-main idle.
- With the UI closed, deliver native Pause/Play/Toggle/Stop/seek/Next. Controls target audition metadata/position; Stop performs paused return; Next has no effect even if injected despite the disabled capability.
- Exercise Preview buttons in cards, ordinary list rows and dedicated Tracks rows with a read-only provider and no physical sync device. Record visible focus, localized accessible names (EN/FR/ES/DE), unchanged multi-selection/basket state and immutable source routing after browse-server changes.

No Story 15.11 installed rows were run during implementation on 2026-09-18. All four target rows, physical media-key delivery, physical audio routing, native-worker recreation and installed loss/restart measurements remain **unverified** until actual records are supplied; local unit/UI/build results must not be copied into those rows.


## Story 15.5 output safety matrix

The earlier 2026-09-13 results do not validate this implementation. Collect fresh
Windows x64, Linux x64, macOS x64 and macOS ARM64 installed package records. Pass
`--output-device-kind physical` for hardware, or `virtual` for an explicitly
labeled virtual-device run. Virtual evidence does not satisfy physical speaker
safety. The collector records sanitized selected/pending/active identity hashes
and transport position before and after every scenario; it omits device names,
raw endpoint identifiers and media source metadata.

For each target:

- Switch between two outputs while playing, loading, buffering, paused, stopped,
  completed and idle. Verify occurrence/queue preservation and measure position
  delta, audible interruption and stop latency. Check differing rates/formats.
- Physically unplug headphones with built-in speakers available. Listen for any
  unexpected speaker playback. Replug and change the system default; playback
  must stay paused until explicit Resume. A healthy selected endpoint must stay
  selected when only the default changes.
- Restart with the saved endpoint absent. Verify unavailable state without name
  matching or fallback. Test duplicate friendly names, rename, a recreated device
  with a different identity, and a failed open.
- Exercise rapid A→B→C selection with Pause, Stop, a new track and Quit. Confirm
  only the latest admitted operation opens output, with no overlap or revived
  audio. A delayed retirement must block new audio while status/Stop/Quit remain
  responsive; retain and inspect shutdown blockers.
- Test sleep/wake, Linux server restart, and other-application audio concurrently.
  Record backend/library versions, server buffering, compressed/PCM high-water,
  measured physical destination and worker cleanup. Do not infer silent or shared
  behavior from compilation or mock adapters.

All four target rows remain unverified until installed physical evidence is
collected. A source-tree macOS build and a Pulse type-check probe cannot replace
those records.

## Story 15.6 native-control evidence

Collect `nativeEvidenceVersion: 1` independently from output evidence. Record the
OS, architecture, desktop session, command path, UI-open/closed state, actual
delivery, authoritative before/after playback state, daemon PID/instance,
generation, and state sequence. Never label an API command as a physical-key
observation.

For each installed target, exercise Play, Pause, Toggle and Stop through the
native API with the UI open and closed; use the tray Resume action while closed;
reopen the UI and verify it reflects the resulting state without replaying a
command. Replace a metadata-rich track with a sparse track and then clear the
session, confirming old fields disappear. Verify output-loss Play is rejected
without rerouting. Observe registration and metadata removal after Quit *before*
relaunch, then verify the new daemon instance registers once.

Physical media keys must be attempted separately with the UI open and closed.
Record observed delivery as a pass. If the desktop routes the key elsewhere or
does not deliver it, record `outcome: limitation`, `delivery: not-delivered`, and
a specific sanitized limitation; do not install a global keyboard hook or claim
API success as physical-key evidence.

### Native observation record fields

Every `before` and `after` state requires `pid` (positive integer), `instanceId`,
`generationId` (UUID), `stateSequence` and `queueRevision` (decimal strings),
`playbackStatus`, `positionMs` (nonnegative integer), and `occurrenceId` (a
consistent anonymous occurrence label, or null for an empty session). Use actual
snapshot values; keep labels consistent across each comparison. Never copy
example values as observations. The collector rejects malformed JSON, non-object
input, unsafe fields and invalid state shapes, then asks for the same entry again
without losing previously entered observations.

Capture before and after snapshots during each action. API and menu transport
commands must advance the state sequence and preserve the occurrence and queue.
Stop must reach `stopped`, reset position to zero and rotate the generation.
For these additional observations, supply a `facts` object with the following
measured or directly observed fields (boolean values are JSON `true`/`false`):

| Observation | Required procedure and facts for a pass |
| --- | --- |
| `menu-resume-ui-closed` | Begin paused at a nonzero position; Resume to active and observe increasing position. `windowStayedClosed: true`, `audibleProgress: true`. |
| `ui-reopen-authoritative` | Pause natively before opening the UI so exact comparison is possible. State, position, generation and sequence remain unchanged. `commandReplayed: false`; `uiPositionMs` and `uiPlaybackStatus` match the daemon snapshot. |
| `metadata-cleared` | Observe rich metadata, replace with sparse metadata, then clear the session. `richFieldsObserved: true`, `sparseMissingFieldsCleared: true`, `emptySessionFieldsCleared: true`. Do not include private titles or artwork addresses. |
| `output-loss-rejected` | Capture paused/error state after output loss, attempt Play and verify frozen position. `playRejected: true`, `outputRerouted: false`, `audible: false`; `selectedOutputBefore` and `selectedOutputAfter` contain the same SHA-256 hash of the selected output ID. |
| `quit-deregistered-before-relaunch` | Retain the last snapshot before exit as `after` (there is no live RPC after exit). Separately observe OS state before relaunch: `registrationReleased: true`, `metadataCleared: true`, `observedBeforeRelaunch: true`, `processExited: true`. |
| `new-instance-reregistered` | Compare the old instance with the relaunched, paused instance; instance IDs must differ (OS PIDs can be reused). `registrationCount: 1` from the OS registration observation. |

Enter actual values for failed checks; the validator will retain them as failed
evidence. Use `{}` for facts on observations without additional required fields.
A physical-key routing limitation still requires before/after state evidence and
an explicit explanation; it never counts as API delivery or a physical-key pass.

### Optional native endpoint binding smoke

On macOS or Windows, this explicit test enumerates concrete native endpoints, opens and releases unstarted silent streams, and verifies an absent stable ID cannot fall back:

```sh
node scripts/build-daemon.mjs test -p hifimule-daemon native_concrete_endpoints -- --ignored --nocapture --test-threads=1
```

This source-build smoke is not an installed-package test and does not prove audible destination, unplug safety, coexistence or sleep/wake behavior. On 2026-09-16 it passed for two outputs on the macOS ARM64 development host; all installed physical matrix requirements above remain unverified.

### User-reported switching result

On 2026-09-16 the user reported that switching between physical devices works and requested continuing implementation. This is a passed manual switching observation; architecture, package hash, device pair and additional scenario details were not supplied. It does not certify the full installed matrix. Linux evidence additionally requires `pulseServerBufferMaxBytes` from daemon health, bounded to 38,400 bytes for the configured 48 kHz stereo float32 stream.

### Platform validation confirmation

All implementation and locally runnable automated checks are complete for story 15.5. The selected-endpoint WASAPI notification adapter also cross-compiles against the Windows ARM64 GNU Rust target; this does not substitute for a complete Windows package/runtime test. On 2026-09-16, the user confirmed that all remaining tests were complete and requested moving story 15.5 to review. This records user-reported completion of the platform validation; no additional per-target logs, package hashes or measurements were supplied in that confirmation. The optional Windows silent binding smoke now includes notification registration/unregistration.

Story 15.5 review refinements: Linux physical outputs with multiple or unknown ports are unavailable because sink pinning cannot prevent automatic headphone-to-speaker port changes. Use a concrete single-port output for physical acceptance; virtual outputs remain explicitly labeled and cannot certify downstream routing. Test rejected analog multi-port routes separately. Evidence requires complete sanitized selected/pending/active descriptors (or explicit null roles), output status/revision/error and transport/position state. The switching scenario must capture different selected identity hashes before and after; absent-startup must capture an unavailable saved output with no active stream.
## Story 15.7 seek evidence

Seek acceptance uses `seekEvidenceVersion: 1`. Each enabled row records OS and
architecture, package revision, backend, provider and server version,
representation/container/codec, operation and playback identity, queue revision,
requested target, prior committed cursor, independently measured decoded
landing, absolute error, transport before/after, compressed and PCM peaks, and
audible outcome. The decoded error must be at most 50 ms. Native API and physical
control observations are separate fields.

Required installed rows are Windows x64, Linux x64, macOS x64 and macOS ARM64
for each enabled Jellyfin original combination: PCM-in-WAV, AAC/ALAC-in-M4A,
Opus-in-Ogg (`ogg`, `oga` or `opus` suffix), MP3 and FLAC. A disabled
provider/format row must include a
reason and ordinary-playback result. Existing Stories 15.4–15.6 records remain
historical evidence and cannot satisfy seek acceptance. At story implementation
time, installed runs unavailable on the current host remain explicitly
`unverified`; source compilation or an ordinary playback smoke does not promote
them.

Boundary/race runs cover zero, exact duration, forward/backward, paused,
repeated/superseded, failure, Stop, replacement, output loss/switch and Quit.
The collector rejects no-op forward/backward success, request-equals-result
without an independent oracle, changed identity/queue, pending/failed targets
shown as committed, contradictory duplicate matrix rows and missing or
unsupported evidence versions.


Review follow-up (2026-09-18): the user reported Jellyfin PCM-WAV seeking works
on both macOS and Linux test systems. These are qualitative field results; the
architecture, PCM depth and numeric landing observations needed for formal
installed rows were not supplied. The user also confirmed that all three first
compressed-batch combinations work on macOS: Jellyfin original AAC-in-M4A,
ALAC-in-M4A and Opus-in-Ogg. These compressed results are also qualitative;
deterministic decoder tests alone do not supply the missing installed metrics.
The second candidate batch adds runtime-verified Jellyfin original MP3 and FLAC
for installed testing. MP3 uses bounded decoder pre-roll to reconstruct its bit
reservoir before target trimming.
Field follow-up: Jellyfin FLAC seeking works on macOS. MP3 initially remained
unavailable because sequential probing did not expose FFmpeg stream duration,
despite Jellyfin providing the displayed duration; MP3 now accepts that positive
provider duration when stream duration is unavailable and still verifies the
opened MP3 codec/container plus the decoded seek landing.

Navidrome candidate coverage uses its authenticated raw Subsonic stream only
when a fresh ping reports `type=navidrome`. Test the same WAV, M4A AAC/ALAC,
Ogg Opus, MP3 and FLAC rows separately from Jellyfin. The HTTP source must
observe a valid `206` response with the requested `Content-Range`; ignored or
malformed ranges fail the seek. Other Subsonic/OpenSubsonic implementations
remain unavailable for seeking.
The validator now rejects an entirely disabled matrix as Story 15.7 acceptance,
unchanged actual/oracle cursors behind different requested targets, wrong-direction
landings, target error above 50 ms, and transport-intent mismatches. This safe
interim gate does **not** satisfy the mandatory usable-seek acceptance criterion.
Record the required installed observations before marking exact
provider/codec/backend/OS/architecture combinations qualified for release.

### Provisional field observations

- 2026-09-18 — macOS, Jellyfin, WAV: user reports that seeking works after the
  runtime qualification fix. This confirms that the control becomes available
  and produces a usable seek on one real setup. Architecture, PCM depth,
  requested/landed positions, numeric error, transport before/after, backend,
  buffer peaks and package revision were not supplied, so this observation is
  not yet an AC9-qualified installed row.

## Story 15.9 continuity evidence

Continuity acceptance uses `continuityEvidenceVersion: 1` and remains distinct
from ordered-album, decoder, callback-counter, VM, and listening evidence. Each
physical row records OS, architecture, build commit, controlled FFmpeg identity
and loaded libraries, CPAL/Pulse versions, endpoint identity hash, fixed output
rate/layout/format, fixture hashes, preparation result, predecessor and successor
occurrence IDs, boundary and presented frame offsets, stream open/close counts,
underruns, capture method, raw capture path and hash, comparison tolerance, and
listening result. The continuity row requires `rawCapturePath` (a local artifact
path), `captureSha256`, `alignmentMethod: "single-global-offset"`, and a signed
integer `alignmentOffsetFrames` applied to the entire capture. Record positive
finite `timingResolutionFrames`, nonnegative finite `timingToleranceFrames`,
finite signed `clockDriftPpm`, and a nonempty `driftAccountingMethod` describing
how drift was measured and accounted for. A passed row requires
`listeningResult: "passed"`; listening supplements the capture comparison.
Missing, malformed, or `unverified` capture details cannot certify success.

Use one globally aligned capture. Do not align each side of the boundary
independently. Compare the captured boundary window against independently decoded,
drained, converted, and concatenated production references. Report added silence,
missing frames, duplicate frames, and clock drift separately. A VM, callback
counter, volume-zero run, or listening result is never labeled physical evidence.

Exercise intentional leading, trailing, and internal zeros; unique boundary
markers; short tracks; validated and absent/ambiguous padding; repeated sources as
distinct occurrences; 44.1/48 kHz; mono/stereo; unsupported layouts; and Pause,
Stop, Next, seek, replacement, output loss, and Quit before readiness, after
readiness, across one native buffer, and after submission before presentation.
For Pause, record the request and backend acknowledgment points. The boundary wins
only if the backend reports it presented by that acknowledgment; unpresented
successor samples must not leak and later Resume must neither skip nor duplicate.

For legacy Apple AAC/M4A without validated start-padding metadata, retain the
entire FFmpeg-decoded signal and record the representation as uncertified for
continuity. `iTunNORM`, the MOV/AAC combination and an AAC filler packet do not
authorize an inferred 2112-frame trim. Verify that intentional silence remains
intact, including files carrying those tags.

For MP3, record whether the source supplies a truthful byte length. The decoded
continuity matrix covers known-length Xing/LAME fixtures. Unknown-length streams
retain ordinary playback but remain uncertified because FFmpeg 9 omits terminal
padding in that path; provider duration is never a substitute.

The production decoder continuity tests require a reference FFmpeg executable
on `PATH`, or `HIFIMULE_TEST_FFMPEG` pointing to it. They reject a mismatch between
its avcodec/avformat/avutil/swresample versions and the linked daemon runtime.
They compare all samples and frame counts after independent per-track conversion
and drain; they do not supply physical-output evidence.

Mark each platform row `unverified` until the physical capture and raw artifact
are present. Source tests and decoder fixtures may support diagnosis but cannot
promote an unverified physical row.

## Story 15.8 ordered-album evidence

Ordered-album acceptance uses `albumPlaybackEvidenceVersion: 1`; earlier
single-track, output, native-control and seek records cannot satisfy it. Every row
records actual OS, architecture, audio backend/runtime and provider version, plus
pseudonymous session/generation/occurrence/source identities, queue revision,
complete ordinal sequence and total count, before/after cursor and transport,
transition cause, local disposition, duplicate-terminal count, and actual
successor-audio outcome.

Required installed exercises are a distinguishable ordered album, natural
advancement with the UI closed, API and native Next, paused Next with no audio,
an induced technical failure followed by same-occurrence Retry, final completion,
and offline Quit/relaunch restoration. Run each applicable Jellyfin and
Subsonic/Navidrome row on Windows, macOS and Linux. Leave unavailable combinations
explicitly unverified; a VM does not certify another architecture, native API
delivery does not certify a physical key, and audible order does not prove
gaplessness.

The validator rejects empty/no-op advancement, wrong or truncated ordering,
dropped repeated occurrences, double advancement, a missing failed occurrence,
paused Next that activates audio, contradictory causes/dispositions, and unknown
evidence versions. EOF/Next/seek/Stop/output-loss races must show that exactly one
committed transition owns the effect and stale work cannot start audio.

### Album observation JSON contract (version 1)

The seven required `cause` values are `naturalCompletion`, `next`, `pausedNext`,
`technicalFailure`, `retry`, `finalCompletion`, and `offlineRestore`. Capture
additional observations when exercising API and native Next or different race
orders. Platform, provider and runtime fields belong to the enclosing record.
Use stable anonymous aliases throughout each observation; never include actual
track titles, endpoint URLs or credentials. Version 1 is an integer (not a boolean
or string). Earlier incomplete version-1 observations require additional capture;
the validator does not infer missing evidence.

Every observation contains these fields:

- `totalCount`: integer from 1 to 10,000; `ordinalSequence`: the complete ordered
  sequence `[0, 1, …, totalCount - 1]`.
- `expectedSourceSequence`: source aliases in expected album order, obtained
  independently from the complete provider fixture. Each alias identifies the
  portable server and track together. `sourceSequence` is the actual queue source
  sequence and must match the oracle exactly. Deliberately repeated source tracks
  repeat their aliases; at least one observation must exercise a repeated source.
- `occurrenceSequence`: one distinct anonymous occurrence ID for every ordinal,
  including repetitions of the same source.
- `before` and `after`: objects containing nonempty string `instanceId`,
  `sessionId`, `generationId`, `occurrenceId`, `sourceId`, and `queueRevision`, plus
  nonnegative integer `ordinal` and `positionMs`, and string `transport`. Source
  and occurrence IDs must match the corresponding sequence entry. Session and
  queue revision remain equal; owner instance remains equal except on relaunch.
- `duplicateTerminalDeliveries`: nonnegative integer; `advanceCount`: actual
  committed successor count, including all duplicate deliveries;
  `audioActivated`: boolean reporting observed audio activation; `disposition`:
  the departed/current occurrence's local outcome after this operation (null on
  successful Retry). Do not infer audio activation from command acceptance.

Record successor snapshots at their committed zero cursor, and record actual
audio activation separately after preparation. The cause-specific assertions are:

| Cause | Before → after transport | Ordinal/cursor | Audio | Disposition |
| --- | --- | --- | --- | --- |
| `naturalCompletion` | active → active | exact successor, zero | true | naturalCompletion |
| `next` | active → active | exact successor, zero | true | explicitSkip |
| `pausedNext` | paused → paused | exact successor, zero | false | explicitSkip |
| `technicalFailure` | active → error | same occurrence and committed cursor | false | technicalFailure |
| `retry` | error → active | same occurrence and committed cursor | true | null |
| `finalCompletion` | active → completed | final occurrence and actual terminal cursor | false | naturalCompletion |
| `offlineRestore` | observed prior state → paused | same occurrence and committed cursor | false | preserved in outcome arrays |

The first three causes have `advanceCount: 1`; the others have zero. Advancing
or retrying requires a new generation. `finalCompletion` also supplies
`terminalPositionMs`, equal to the observed after cursor and at least the before
cursor. `offlineRestore` supplies `offline: true`, new instance and generation
IDs, `occurrenceSequenceAfter` and `sourceSequenceAfter` equal to the complete
pre-relaunch sequences, and `outcomeSequenceBefore`/`outcomeSequenceAfter` arrays
of identical length and values (each null, naturalCompletion, explicitSkip, or
technicalFailure). These fields establish retention of repeated occurrences and
local outcomes without exporting media identities.

The old scalar `beforeOrdinal`/`afterOrdinal` and `failedOccurrenceRetained`
claims cannot replace these observed identity/state objects. A syntactically valid
record alone cannot certify the fixture oracle or physical audio: the tester must
capture those observations on the stated installed platform.

## Story 15.10 album loudness evidence

Album loudness acceptance uses `albumLoudnessEvidenceVersion: 1`. Run the same
production-pipeline fixture set on Windows x64, Linux x64, macOS x64 and macOS
ARM64. Record build commit, OS and architecture, controlled FFmpeg ABI, native
backend, provider/server version, anonymized album/source identities, fixture
SHA-256, source suffix and content type, selected representation/container/codec,
declared album gain `D`, declared album peak `P`, frozen f32 scalar bits and typed
reason, output rate/layout, reference peak, converted peak, maximum absolute
sample error, exact frame counts and boundary counts. Use scalar tolerance `1e-7`
and packed-f32 sample tolerance `2e-6` unless a codec-specific tighter oracle is
documented.

The required digital matrix includes zero, negative and positive gain; excessive
boost constrained by the `-1 dBFS` decoded sample-reference ceiling; intentional
zeros, positive/negative samples and impulses; two distinguishable album tracks
whose level ratio is preserved; short tracks and decoder/resampler drain;
mono/stereo and 44.1↔48 kHz conversion; valid, absent, partial, malformed,
conflicting and order-reversed metadata; provider plus embedded ReplayGain; and
unsupported/transcoded representations. Same-rate/layout qualified rows must
show `peak <= ceiling + 2e-6`. Converted rows compare every sample against an
independently converted unity reference multiplied once by the frozen scalar and
must report the observed post-conversion peak without claiming a universal bound.

Lifecycle rows cover seek, Next, natural handoff, Pause, repeated Pause,
submitted-tail replay, Resume, source Retry, output recreation, paused restart,
stale album resolution, failed replacement, appended nonmembers, SelectCurrent,
same track IDs on different servers, and a second successful album replacement.
They must retain one policy for original members, unity for nonmembers, exact
Story 15.9 frame/boundary counts, and no squared gain on replay.

Digital sample evidence is separate from physical output. For each installed
target, record OS/interface volume and processing state plus a physical capture
or listening limitation. A digital pass does not certify true peak, inter-sample
peak, DAC/analog level, audible continuity or OS processing. At implementation
time, controlled local decoder fixtures cover WAV production decode, exact unity,
single scaling and drain; persistence and lifecycle tests cover policy fencing.
Installed Windows, Linux, macOS x64 and physical-output rows remain unverified
until those target runs and captures are attached.

Implementation verification on 2026-09-18 used commit baseline
`66c37bb1da77e2a7c0eff4ba284aba6e7c2ef404` plus the Story 15.10 working tree on
macOS 27.0 ARM64. The controlled runtime reported FFmpeg 9.0.1 with
libavcodec 63.1.101, libavformat 63.1.101, libavutil 61.1.101 and libswresample
7.1.101. The production WAV fixture
`generated-seek-pcm16.wav` had SHA-256
`2cb33b052c4a2dbaa2ca42bb62ff2e518b614b9c313c4b908d5236989ba21fdc`.
The macOS ARM64 daemon build and controlled production-decoder tests passed,
including exact-unity comparison, one f32 multiplication per emitted sample,
unchanged frame count and decoder/resampler drain. These are digital PCM results;
no CoreAudio interface capture, OS-volume observation or physical-output result
was collected.

Actual daemon cross-builds were attempted for `aarch64-unknown-linux-gnu` and
`aarch64-pc-windows-gnullvm`. The controlled Rust 1.93 build environment lacked
the target `core`/`std` artifacts and the host does not provide the matching
native audio/FFmpeg linker environment, so neither produced a target binary.
Windows, Linux, macOS x64, all physical-output rows and the complete installed
gain matrix therefore remain explicitly unverified.


Review remediation verification (2026-09-18, `0c18afe` plus the review working
changes) added a real OpenSubsonic HTTP adapter fixture, the shared ordered
admission plan, a file-backed SQLite reopen, frozen initial/successor policies,
and production FLAC decode into boundary and submitted-tail consumers. Two
4,003-frame stereo tracks at 48 kHz contain exact zeros and signed amplitudes
of 0.25 and 0.5. Provider gains of -6, 0 and +6 dB with album peak 0.5 are checked
against independent f64 calculations, including the +6 dB peak cap. Deliberately
conflicting embedded ReplayGain tags do not change those samples or their 2:1
level ratio. A seek to frame 123 retains the expected 3,880 frames; repeated
Pause with partial replay retains the original scaled samples without a second
multiplication. The same test reopens the database and asserts paused restore.

Additional WAV fixtures cover mono/stereo conversion in both 44.1/48 kHz
directions with gains 0.5 and 1.5, per-sample comparison to the version-matched
FFmpeg CLI, and converted peak reporting. Owner tests cover seek, Next, presented
handoff, duplicate presentation, source/output failure and Retry, transactional
failure and storage Retry, restart/restore Retry, failed replacement and Next
into an appended nonmember. The last case exposed and fixed the predecessor
policy being copied into the destination response.

Current verification: 257 playback tests passed (6 ignored), 963 full daemon
tests passed (6 ignored), 33 installed-evidence validator tests passed, and the
macOS ARM64 daemon built successfully. These are digital and owner-state tests;
actual native worker recreation, physical captures, Windows/Linux runtime runs
and macOS x64 runs remain open. Existing platform rows are not upgraded by these
local results.

## Story 15.12 destination evidence

Automated daemon and production-component DOM coverage exercises the no-device
Playback default, ordered managed/pending arrivals, stale-probe fencing,
selected-removal fallback, target-safe pending setup, structured discovery
failures, shared playback snapshot ownership, Preview/main separation, bounded
queue metadata pages and physical-action locking. These are mock/local runtime
checks, not installed hardware evidence.

The following installed rows remain open and must record OS, architecture,
commit, physical device/interface and observed focus/announcement behavior:

- [ ] Windows: no-device launch; managed/blank/overlapping arrival; removal; open failure; reconnect; active main and Preview.
- [ ] Linux: no-device launch; managed/blank/overlapping arrival; removal; open failure; reconnect; active main and Preview.
- [ ] macOS x64: no-device launch; managed/blank/overlapping arrival; removal; open failure; reconnect; active main and Preview.
- [ ] macOS ARM64: no-device launch; managed/blank/overlapping arrival; removal; open failure; reconnect; active main and Preview.

No row above is promoted by source inspection, DOM mocks, daemon unit tests or
the pre-existing Story 15.11 digital audio evidence.

## Story 15.13 manual queue evidence (2026-09-19)

Local macOS ARM64 owner/persistence and production-component DOM tests cover
ordered/repeated append identities, occurrence-only remove/move, no-op stability,
authoritative conflicts, scoped bounded paging, restart-paused restoration,
keyboard-native action buttons, deep-page locator requests and browser-selection
preservation. The controlled FFmpeg build wrapper verifies the local daemon ABI;
these checks do not certify installed audio or physical output.

Recorded local mock/unit evidence: macOS 27.0 (26A428), arm64, repository HEAD
`a9e4a4e2868ffcf5a559834e90731fbfd61b0559` plus the uncommitted Story 15.13
working tree, 2026-09-19T09:36:57Z. The controlled full daemon run passed
1,006 tests with 6 diagnostic/hardware fixtures intentionally ignored; focused
Playback passed 285 with 6 ignored; authenticated RPC passed 120; production
destination/playback component tests passed 50; installed-evidence validators
passed 33 and session-evidence validators passed 2. The UI production build and
`git diff --check` also passed. These are local automation results, not an
installed-package or physical-audio certification.

Review-patch verification on 2026-09-19: macOS 27.0 (26A428), arm64,
`cc7b148` plus the review working tree. Full controlled daemon tests: **1,021
passed, 6 ignored**; destination/playback production-component tests: **68
passed**; frontend production build, 33 installed-evidence validators, 2 session
evidence validators and whitespace checks passed. The original implementation
counts above are historical, not the review-patch result.

New regressions exercise atomic boundary-versus-edit admission in both PCM-slot
directions, native-tail and scratch rendering, delayed HTTP cancellation, stale
provider tickets and inactive-decoder retirement. Owner/storage coverage adds
same-revision advancement races, the active-capacity ceiling with longer history,
Preview-to-manual frozen-current gain across return/restart, v4 album/manual
migration and transaction rollback. Authenticated production-router assertions
cover repeated source identities, actual move/remove order, receipt replay and
protected-current rejection. UI tests now use real store notifications and
connected-focus semantics for deep-page navigation, independent region recovery,
canonical-current display, refresh failures and invalid locator recovery.

These controlled tests do not execute actual native device submission timing,
physical audio, screen readers or responsive OS layouts. Linux and Windows
offline target checks were attempted but failed before daemon compilation with
E0463 because the selected toolchain could not find the target standard
libraries. No installed-platform row is promoted by this review.

- [ ] Windows installed: append/move/remove, repeats, edit-versus-boundary race, Preview edit, keyboard and screen-reader focus, long history.
- [ ] Linux installed: append/move/remove, repeats, Pulse submission race, Preview edit, keyboard and screen-reader focus, long history.
- [ ] macOS x64 installed: append/move/remove, repeats, callback race, Preview edit, keyboard and screen-reader focus, long history.
- [ ] macOS ARM64 installed: append/move/remove, repeats, callback race, Preview edit, keyboard and screen-reader focus, long history.
- [ ] Physical-basket mutation guard R16 inherited from Story 15.12 remains unresolved; Story 15.13 queue actions introduce no basket path and do not certify that deferred acceptance item.

## Story 15.14 floating playback bar evidence (2026-09-19)

Implementation uses the user-selected **B: two-row bar**, with icon actions,
hover/focus hints, and a full-width timeline. Baseline:
`e35b1365a4c6db9fde3f1cfce5905feb0d83e827` plus this working tree. Host:
macOS/Darwin ARM64. No installed package was built or certified in this run.

Automated results: **80/80** production-component/store UI tests pass with
`node --test scripts/tests/playback-ui.test.mjs scripts/tests/destination-ui.test.mjs`.
`npm --prefix hifimule-ui run build` and `git diff --check` pass.
Vite reports the existing mixed-import and large-chunk warnings. No daemon/RPC
production code changed, so no daemon/audio test result is claimed.

The browser fixture `hifimule-ui/tests/playback-bar.html` mounts the actual
PlaybackControls, shared store, catalog, stylesheet and locked Shoelace package.
Only the Tauri RPC boundary and example library/basket content are simulated.
Run the UI Vite server and visit `/tests/playback-bar.html`; its controls exercise
width, text scale, language, Preview, idle, output loss and connection loss.
This fixture does **not** certify the installed application, virtualized rows,
nested Tracks/curation scrollers, real basket actions or physical audio.

Observed in the Codex in-app browser, with real layout and keyboard events:

| CSS viewport | Bar width × height | Content bottom / bar top | Bar right / basket left | Final-row bottom | Horizontal overflow |
| --- | --- | --- | --- | --- | --- |
| 1280×860 | 914×117 | 669 / 681 | 930 / 950 | 621 | None |
| 1000×860 | 634×117 | 669 / 681 | 650 / 670 | 621 | None |
| 800×860 | 446×161 | 642 / 654 | 462 / 482 | 626 | None |
| 599×860 | 261×176 | 629 / 641 | 269 / 281 | 613 | None |

These measurements include the fixture's diagnostic header; split-panel width
varies as its retained divider is resized. The final row was focused and scrolled
into view before measurement. Each final row fits above the actual bar bounds.

- The browser accessibility tree exposes named Pause, Stop, Next, Browse library,
  output and Preview Return buttons. Hidden text inside the Shoelace button slot
  was necessary: an `aria-label` on its host alone did not name every inner button.
- Native range ArrowRight issued one seek. Preview Return issued one command and
  displayed the fixture's returned paused main state. These are UI routing checks,
  not proof of audio restoration or daemon intent policy.
- Escape from the native output select closed the chooser and returned focus to
  the inner button of the output `sl-icon-button`.
- At 1000×860, the chooser measured 632×96 px, x=0–632, y=614–710, with actual
  `top-end` placement and no basket overlap. A real renderer exposed two issues
  that were corrected: the tooltip needed a measurable trigger wrapper, and
  backdrop filtering the bar itself trapped the fixed popup. Blur now belongs
  only to a pointer-transparent pseudo-element.
- At 900×640 with 200% text and German disconnection guidance, the bar measured
  514×270 px, with 484 px of internally scrollable content and no horizontal
  overflow. Keyboard activation brought Refresh into view and performed a read
  without replaying transport. The height cap preserves browsing space under
  constrained text/window combinations; controls remain in the normal tab order.
- Rendered status color is `rgb(176,186,198)` on a
  `rgba(21,29,49,.96)` backing. Conservative compositing over pure white gives
  contrast ratios of **7.67:1** for status, **13.75:1** for primary text and
  **7.91:1** for amber warnings; dark application backgrounds improve these bounds.
  Native screen-reader announcements were not tested.

Post-feedback refinement on the same host moved the Library/Playing surface
switch into the bar and removed the top Playback chip, Playback page heading,
Back to library action, and duplicate current-occurrence block. The shared page
title now changes from Library to Playing. The source label became the configured
server icon before the title, with the server name retained as a hoisted hint.
Routine active/paused status remains available to assistive technology without a
visible panel; idle, Preview, loading, connection, output, seek, and error guidance
opens as an absolutely positioned panel above the bar, so it does not change the
bar's measured height. The Library hint uses `top-end` placement and grows toward
the library rather than beneath the basket.

The revised fixture was checked in French at the available 641 px fixture stage:
the bar remained 305×131 px both with routine Playing status hidden and with the
disconnected guidance panel visible above it. The Playing switch changed the
header, hid its subtitle, exposed the queue surface, changed to the Library icon,
and showed “Parcourir la bibliothèque” above and inward from the split divider.
Repository-wide JavaScript tests pass **141/141**; the focused destination/playback
suite remains **80/80**. The production UI build and whitespace check pass.

Remaining required real-application observations (do not treat the fixture as a pass):

- [ ] Nested Tracks artist/album/track panes and playlist curation: final-row keyboard actions, long lists and divider extremes.
- [ ] Production virtual library rows, Playback current/upcoming/history paging and physical basket bottom actions.
- [ ] Installed macOS ARM64: real Preview/Stop restoration, output removal/reattachment, daemon loss/recovery, full application at minimum size and 200% browser zoom.
- [ ] Installed macOS x64: same scenarios, theme and screen-reader observations.
- [ ] Installed Windows: same scenarios, forced-colors/high contrast and screen reader.
- [ ] Installed Linux: same scenarios, themes and screen reader.
- [ ] Reduced-motion, high-contrast and no-backdrop-filter preferences in supported installed webviews; CSS fallback exists but preference behavior is unverified.

The Story 15.12 R16 physical-basket mutation gap remains open. No installed row
from earlier stories is promoted by these results.

### Story 15.14 review-patch verification (2026-09-19)

Source: `3b74774` plus review working tree, macOS ARM64, Codex in-app browser.
All seven current-change patch findings are resolved. The **88 focused UI tests**,
full repository JavaScript suite, production TypeScript/Vite build and whitespace
check pass. Existing Vite mixed-import/chunk warnings remain. New deferred-promise
tests cover outgoing basket-save failure, superseded Playing reads/mutations,
disposal, explicit retry after selection failure and retained queue-entry focus.

The approved guidance overlay now has a persistent localized show/hide icon in
the bar. In the real renderer, French disconnected guidance at a 599px fixture
stage occupied y=350.6–442 over the final row at y=352.8–388.8. Enter and Space on
“Masquer les informations de lecture” removed the visual obstruction; the bar
remained 155×209px, focus stayed on the toggle, and “Focus final row” restored
focus to Library row 50. Repeated unchanged polls did not reopen the guidance.
It remained possible to reopen it explicitly. At a 900px fixture stage with
200% fixture text, the same hide/reopen/final-row sequence passed, the bar
remained 424×310px, and there was no horizontal page overflow. These are fixture
stage dimensions, not a native-window or browser-zoom certification.

Tab from the final library row reached the source icon wrapper. The accessibility
tree named it “Source : Home Jellyfin — music collection”, and its hoisted tooltip
became visible on keyboard focus. The icon remains decorative within that named
focus target. Source presentation stays hidden until a snapshot supplies a source.

The story and sprint remain `in-progress`: T1/T4 full-application checks, installed
OS/theme/screen-reader checks, and the separately recorded pre-existing R8/R9
issues are not completed by these patches. No earlier installed-platform row is
promoted, and no daemon/audio behavior is certified by these UI checks.

## Story 15.15 Back evidence carried into the release gate (2026-09-19)

Source verification for Story 15.15 passed the complete controlled workspace,
including 1,038 daemon tests with 6 intentional diagnostic/hardware ignores,
152 Node tests, the production UI build, formatting and whitespace checks. Back's
3,000 ms boundary, predecessor navigation, Preview isolation, persistence-first
commit, generation fencing and native Previous routing have automated coverage.
Those results remain source/automation evidence only.

- [ ] Windows x64 installed MSI and NSIS: physical Previous/media key, 0/3000/3001 ms, paused intent, output inhibition and accessible retained Back focus/help.
- [ ] Linux x64 installed deb and AppImage: the same Back matrix through the real desktop/native route and physical output.
- [ ] macOS x64 installed DMG: the same Back matrix through Developer ID/notarized production packaging and physical media keys.
- [ ] macOS ARM64 installed DMG: the same Back matrix through Developer ID/notarized production packaging and physical media keys.

## Story 15.16 compact browse evidence carried into the release gate (2026-09-19)

Story 15.16 passed 159 Node tests, its production TypeScript/Vite build and
whitespace checks. Production modules were rendered across 24 locale, width and
text-size combinations, but IPC was mocked and the installed macOS application
used for comparison was baseline-only. These results do not certify a packaged
webview, real provider capability changes, OS scaling or a screen reader.

- [ ] Every installer row: EN/FR/ES/DE, 599/800/1000/1280 px probes, actual 900×640 minimum window, divider extremes and 200% OS text scaling.
- [ ] Every installer row: real provider switching, stable mode nodes/listeners/focus, capability filtering, Grid/List rules and no-refetch navigation.
- [ ] Every installer row: Playback and Preview active with a physical basket; no playback, source-routing or basket side effect from compact browse controls.
- [ ] Every installer row: final-row keyboard reachability, visible focus, supported-theme contrast and native screen-reader observations.

## Story 15.17 release evidence and decision (2026-09-19)

Release candidate 0.15.0 now has a machine-readable four-target contract and an
additive v2 evidence schema. The required end-user installer identities are MSI,
NSIS, deb, AppImage, macOS x64 DMG and macOS ARM64 DMG. The aggregate is derived
from all six records; a missing, failed, unsupported or blocker row cannot be
hidden by another target. App bundles and extracted closures are supplemental,
not substitutes for installer execution.

Inherited source defects R16, R8 and R9 are resolved in the current working tree:
user basket mutations share a physical-target admission boundary while trusted
reconciliation bypasses it; conflicting seeks discard queued work and await an
authoritative refresh; command errors clear on occurrence/session/generation
replacement while same-identity failures persist. Controlled store, DOM and
promise regressions pass. This corrects the stale open wording above without
promoting any historical installed result.

Current release records are explicit blockers rather than fabricated passes:

| Target/package | Decision | Missing evidence |
| --- | --- | --- |
| Windows x64 MSI | blocker | Immutable Authenticode-signed artifact; clean install/0.14.0 upgrade; real playback/lifecycle/UI/resource matrix |
| Windows x64 NSIS | blocker | Immutable Authenticode-signed artifact; clean install/0.14.0 upgrade; real playback/lifecycle/UI/resource matrix |
| Linux x64 deb | blocker | Immutable package/private closure; Ubuntu 22.04 desktop/Pulse/physical-output install and upgrade matrix |
| Linux x64 AppImage | blocker | Immutable package/private closure; Ubuntu 22.04 clean launch and real playback/lifecycle/UI/resource matrix |
| macOS x64 DMG | blocker | Developer ID-signed/notarized artifact; x64 floor/current clean install/upgrade and physical-output matrix |
| macOS ARM64 DMG | blocker | Developer ID-signed/notarized artifact; clean profile/0.14.0 fixture/providers/physical-output matrix |

Aggregate decision: **blocker**. Publishing remains outside this story. Replace a
blocker record only with sanitized evidence tied to the immutable artifact hash,
exact source revision, provider/version/capabilities and install/upgrade environment.
Physical continuity and other material captures must use an immutable CI/release
artifact URI, SHA-256, capture metadata and retention policy; a local path is not
release evidence.

## Story 16.5 Radio track loudness evidence (2026-09-28)

The local source fixture ran on macOS 27.0.0 ARM64 with Rust 1.98.1 and the
controlled FFmpeg 9.0.2 runtime (libavcodec 63.1.102, libavformat 63.1.102,
libavutil 61.1.102, libswresample 7.1.102). It builds two 4,003-frame FLAC
tracks from 44.1 kHz stereo PCM and decodes/resamples them at 48 kHz. The
OpenSubsonic mock supplies independent track pairs `(-6 dB, 0.5)` and
`(+6 dB, 0.8)` while embedded FLAC tags deliberately disagree. Assertions
compare the frozen scalar to independent f64 calculations within `1e-7`, every
packed f32 sample including the resampler tail within `2e-6`, seek slices,
exact boundary frames, Pause replay, and absence of a second multiplication.
Provider parsing, source-bound SQLite policy, schema-10 migration rollback,
paused restore and Preview isolation have separate deterministic tests.

These are digital source tests. The four Build workflow jobs for Windows x64,
Linux x64, macOS x64 and macOS ARM64 have not run on the Story 16.5 source tree.
Installed playback, native interface capture and physical output are unverified.
Sample-peak evidence applies to the declared decoded reference only; converted
and physical peaks, true peak and equal perceived loudness are not certified.

## Story 16.6 Play something installed evidence (2026-09-28)

The source implementation targets the daemon-owned `tray-icon` menu: Windows notification-area tray, Linux desktop indicator/tray, and macOS menu-bar status item. The macOS Dock menu is not an equivalent surface. The floating bar uses the same `playback.startSelection` operation. Local source tests and build results must be recorded separately from an installed package observation.

For every installed row below, record OS and architecture, installer identity and hash, menu surface and screenshot, configured source fixture and first recording/source/occurrence, selected audio output, and the authoritative session before and after each action. Test Play something with the window closed and no sync device, then close the window through refill and reopen it. Compare with Resume from a paused Radio (same session, queue, position and exclusions). Repeat Play something and race slow selection with Stop, Resume, Preview, replacement and Quit. Include missing/invalid setup, unavailable/empty sources, first-track preparation failure, output loss/reconnection, native transport, and bounded refill with artist transition/fresh-center and deduplication. In the bar, exercise keyboard focus, setup/output routes, Library/Playing navigation, narrow/medium/wide widths and 200% text scaling. Record physical audible output separately from digital/owner state.

| Installed target | Intended menu surface | Installed menu/bar and UI-closed result | Physical output result |
| --- | --- | --- | --- |
| Windows x64 MSI/NSIS | Notification-area tray | Unverified | Unverified |
| Linux x64 deb/AppImage | Indicator/tray in supported desktop session | Unverified | Unverified |
| macOS x64 DMG | Menu-bar status item | Unverified | Unverified |
| macOS ARM64 DMG | Menu-bar status item | Isolated copied DMG app rendered the connection screen and its daemon returned the expected missing-setup error; menu/bar and configured UI-closed flow remain unverified | Unverified |

This table does not promote Story 15.17 or 16.5 platform checks. Replace each unverified cell only with evidence from the matching installed artifact and architecture.

The local macOS ARM64 packaging attempt produced `HifiMule_0.16.1_aarch64.dmg` (SHA-256 `6f10072acedd383342c317c3a5906e85e0fcd905f869e4c51f1ce399cb7f9213`). The copied `.app` passed `codesign --verify --deep --strict` and its daemon executable reported Mach-O arm64. An isolated launch using `HIFIMULE_APP_DATA_DIR=/private/tmp/hifimule-story16-profile` started the daemon and opened a HifiMule Hub window, but the window remained blank in both screenshot and accessibility inspection. The UI process exited cleanly and the isolated daemon accepted `daemon.quit`. No first-track, refill, native-control, output, or platform-menu pass is inferred from this attempt. This local copied bundle is not an immutable release installation record.

A subsequent package rebuild after the menu status change succeeded with SHA-256 `2478f729c51e99c4e67eff39d048267049d4b6a9b26f49056e4e5721d1660a7d`. The final local rebuild, including direct Playback settings activation, produced the ARM64 DMG with SHA-256 `edf9ad2b548a549f395c59cc3a0e2b93c5a10e68926202757de6fed45dceb3df`. Neither rebuilt DMG has been installed or smoke tested. Their hashes are packaging records, not installed behavior evidence.

The Story 16.6 review patch built an ARM64 DMG with SHA-256 `3db56d10fda1e029ffb96bdab6942bb639ac0a2a37db46d5194fcee3b978227d` on macOS 27.0 ARM64. The app passed strict code-signature verification, was copied from the mounted DMG into an isolated test location, and launched with a separate empty profile. The main webview rendered the media-server connection screen, so the earlier blank-window observation did not recur. The daemon answered `daemon.health` and `playback.startSelection` returned `PLAYBACK_SELECTION_SETUP`, as expected without saved sources. After closing the isolated UI, launchd still reported the daemon running and an authenticated health RPC succeeded. No configured first track, status-menu interaction, floating bar, replenishment, or physical output was verified. The copied local package is not immutable release evidence.

A final rebuild after the activation route-ready guard produced SHA-256 `34694c545dadfefdfcdf77208cd6e5749ed84297b875e0c3b0e37b303db752b3` and passed strict code-signature verification. This final DMG has not been installed or smoke tested; the isolated observations above apply to the preceding package hash only.
# Story 16.14 network-profile evidence handoff

## Story 16.13 controlled coexistence

Run the fixed profiles in [`playback-evidence/16-13-coexistence-template.md`](./playback-evidence/16-13-coexistence-template.md) against the same workload and observation interval. Preserve playback-only, sync-only, and combined raw runs. Record physical output/buffering separately from callback counters, provider staging separately from device-writer rate, every sanitized decision/reason/scope, and recovery time.

The healthy/device-limited case passes only with zero protection decisions and combined median sync throughput within 5% of sync-only. The constrained shared-source case must delay only future matching-source admissions and return to normal after the full recovery policy. Exercise cancellation during a wait, multi-source fairness, seek/output/session replacement, Pause expiry, Stop/end, Preview isolation, and Quit/checkpoint ordering. Slow device writes alone must produce no restriction.

These controlled results do not certify sustained installed behavior. Story 16.14 owns installed Windows x64, Linux x64, macOS x64, and macOS ARM64 soak/release evidence; leave unavailable rows explicitly unverified.

For each installed run, record: build/commit, OS and architecture, provider/server version,
portable server ID hash, representation IDs and sanitized descriptors, profile phases in monotonic
milliseconds, delivered bytes and eligible duration, compressed/PCM high-water bytes, buffering
event count/duration, boundary switch count/reasons, actual recovery boundary, and final outcome.
Use at least stable-fast, sustained-slowdown, jitter/burst, outage/recovery, and explicit-cache
profiles. Verify 8 MiB compressed and 1 MiB PCM per slot (16 MiB/2 MiB aggregate), 64 KiB reader
chunks, <=1 MiB network chunks, the 7,274,496-byte retained compressed window, 500 ms PCM target,
100 ms startup/refill, and 60-second preparation deadline. Story 16.12 unit/provider evidence is
not installed Windows/macOS/Linux certification.
