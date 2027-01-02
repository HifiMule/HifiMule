# Changelog

## v0.24.0 - 2027-01-02

HifiMule has a **new native interface**. No web browser is hidden inside any more: with the first page of a large library open, the window takes about 54 MB instead of 265–273 MB, measured on macOS without the background program. You can reach everything with the keyboard, and screen readers announce what changes. Your servers, passwords, profiles and devices are kept when you upgrade, but a basket never saved to a device, a language chosen by hand and snapshots still waiting to be sent are not. macOS 13 is the new minimum, and on macOS and Linux you should choose Quit in the tray menu once after upgrading.

You can now try syncing to an **iPod with Apple's own software**, without iTunes. This is at the **alpha** stage: it writes to the iPod's music library, and has been used on a single iPod video on macOS so far, so choose an iPod whose content you can put back. Set its device mode to Apple, and your music, playlists, podcasts, audiobooks and covers go into the iPod's own library, while the songs you play on it are reported to your server. You can pick a profile for AAC 256 kbps, AAC 128 kbps or Apple Lossless. HifiMule writes the details of your iPod to its log, without the serial number, and the README shows how to add them to a report. Please tell us how it goes, even when it works.

Older players skip between songs faster with a **maximum cover size**, which reduces large covers inside the files without touching the audio. Syncing works again when you leave the music folder empty, saving a snapshot to server playlists no longer freezes HifiMule, and the size gauge stays steady while you fill the basket. HifiMule also warns you before it sends a password over unencrypted HTTP, and a device can no longer start a sync or send its playback history on a computer where you have not allowed it.

## v0.23.0 - 2026-12-25

You can now listen to audiobooks and podcast episodes from **Audiobookshelf 3.x** servers without playback being rejected because of the server version. HifiMule accepts direct-play sessions across both the 2.x and 3.x version lines while keeping its existing checks for supported audio formats and streaming behavior.

When a server cannot provide a format your device needs, HifiMule now **falls back to local encoding** instead of skipping the file. If the server returns an unconfirmed or incompatible content type during sync, the already-fetched original is converted on your computer to the target format your device profile requires. This also unblocks M4B audiobooks in sync preview when the server cannot confirm the format, and Ogg Vorbis sources now encode correctly during local conversion.

Playback is more resilient too: when a track fails with a transient error, HifiMule now **retries automatically with an incremented attempt** instead of stopping, so playback recovers without you having to restart it manually. You also land on the server you just added in the Server Hub, and skip messages now hint at local encoding when a format is unavailable from the server.

## v0.22.0 - 2026-11-30

You can now **export M4B audiobooks as chapter files** when converting them on your computer for your player. Embedded chapter markers become separate files in the device profile's target format, with ordered filenames that retain chapter titles and existing numbering where possible. Compatible originals stay intact, while books without usable chapter markers convert to a single file.

An automatically maintained **book playlist** lets you play exported chapters and multi-file audiobooks in the right order. The M3U file sits beside the audio in the book folder, and sync keeps it up to date or recreates it if it goes missing. Books from different sources stay separate even when they share a folder, and your unrelated or edited playlists are preserved.

Sync preview now accepts Audiobookshelf books and podcast episodes that need local conversion, with space estimates based on the converted output. Large M4B chapter exports can use additional temporary space when your computer has room, and chapter transfers recover from interruptions on a later sync. Shorter chapter names avoid repeated numbering, and failed device writes get one retry.

## v0.21.0 - 2026-11-04

You can now **build and maintain your Rockbox database on the computer** as part of sync, avoiding the long database build on the player. Enable **Maintain database after sync** in Device Settings to create or update a Rockbox 3.15 or 4.0 database while keeping existing ratings and playback history. The feature works with mounted mass-storage players using the standard `.rockbox` location, and leaves indexed tracks outside HifiMule's ownership in place.

With **Sync ratings when supported**, you can send ratings made on your Rockbox player back to Navidrome and fill unrated device tracks from their original server account. Existing positive device ratings and deliberate clears are respected, while failed updates remain pending for a later sync. Rating sync is optional and independent of database maintenance; enable **Gather runtime data** in Rockbox so your player saves its ratings.

Database updates reuse metadata from newly transferred files on your computer and retain unchanged indexed tags, reducing reads from the player. Only database files whose contents change are replaced. Interrupted writes recover when you reconnect and sync, while missing or unreadable audio produces warnings with the affected paths and keeps existing history available for retry. New guides help you configure Rockbox, collect troubleshooting logs, and share device profiles.

## v0.20.0 - 2026-10-24

You can now **encode sync audio on the computer** instead of asking the server to convert it. Choose the encoding location separately for each server, then let your device profile decide which originals to keep and which files to convert. Local encoding also lets you convert Audiobookshelf books and podcast episodes for players that need another format. Downloads, conversion, and device writes overlap, with encoding concurrency and staging sized automatically for your computer.

The new **Device profile manager** lets you create, clone, and edit profiles without hand-editing configuration files or connecting a device. You can choose supported formats, conversion quality, audio limits, default media folders, and folder artwork. New **M4B presets** cover compatible modern DAPs, Rockbox players, PocketBook readers, and Android / Voice, while Garmin gains explicit M4B support and separate audiobook and podcast folder defaults. Enable **folder artwork** to give music, book, and podcast folders covers or portraits, with optional desktop folder icons on supported systems. Rockbox presets turn artwork on by default for new devices.

You can audit a local audio library with the bundled **mediacheck** tool, which checks complete files and reports healthy, recoverable, and bad sources without modifying the originals. AC3 audio is now supported for playback, local conversion, and auditing. Device setup now lets you choose whether to reconcile externally managed files before each sync, and the basket separates expected file size from its safety reserve. Music uses disc-and-track filenames, with stable suffixes keeping distinct tracks separate when names collide, while inline validation helps you enter valid numeric settings. Jellyfin playlist entry order are now preserved.

## v0.19.0 - 2026-10-17

You can now **recognize music already on your device** when configuring a populated music folder. An optional scan matches compatible files against your active server and adds them to your basket without copying the audio again, grouping complete artists and albums where possible. Imported matches become managed music and follow the usual removal rules. Normal sync also recognizes compatible selected music added later, while **Force Sync** replaces managed selected copies.

Your basket and Auto-Fill capacity estimates now account for the device's output profile when transcoding, and the capacity bar shows space occupied by synced Auto-Fill music. Newly transferred **Audiobookshelf audiobooks** receive current book titles, authors, and part ordering in their embedded tags while preserving audio, artwork, and chapters. You can use Force Sync to refresh tags on existing copies after correcting metadata on the server.

Keyboard navigation, screen-reader feedback, focus handling, and layouts for compact windows and enlarged text improve throughout the interface. Your basket keeps its scroll position when items are removed or refreshed, and device setup refreshes imported selections correctly. Music sync can now replace an untracked file at a selected track's exact destination; when multiple selected tracks resolve to the same filename, it keeps one file and continues, preserving playlist references. Mass-storage setup also avoids descending into protected system folders during its initial accessibility check.

## v0.18.1 - 2026-10-14

You can now listen to audiobooks and podcast episodes from **Audiobookshelf 2.37.1** without playback being rejected because of the server version. HifiMule accepts direct-play sessions across the 2.x version line while keeping its existing checks for supported audio formats and streaming behavior.

If your Audiobookshelf server lives beneath a path such as `/audiobookshelf/`, playback now keeps that configured path when opening book parts and podcast episodes, even when the server returns a media link without it. Each link is also checked against the selected item and audio file before HifiMule requests the audio.

## v0.18.0 - 2026-10-12

Large-library syncs now use less memory during transfers and save device metadata in batches, reducing repeated work as your collection grows. **Compressed device manifests** keep synced-file metadata smaller while preserving your device settings and recovery information; existing JSON manifests migrate when HifiMule successfully saves them. You can also tune copy buffers, temporary staging, and checkpoint frequency through the new **sync performance settings** in `config.json`, with changes taking effect on the next sync without restarting the app.

Your basket's capacity estimate now includes space that can be reclaimed from files HifiMule already manages, and **Auto-Fill** budgets no longer count as extra selected files. This keeps capacity warnings and fill limits consistent when you refresh an existing device library. Automatic syncs can also carry out large managed-file cleanup once at least 24 hours have passed since your last successful sync.

Saving an unchanged passthrough profile no longer creates an unnecessary full-library replacement. If an eligible mass-storage device still has a stale profile-change flag, you can explicitly confirm in Device Settings that its existing files match passthrough, without copying or deleting audio. This release also avoids misleading read failures from empty Windows optical drives and retries temporary locks when saving device metadata.

## v0.17.0 - 2026-10-05

You can now start **Radio** from the playback bar or tray and let HifiMule choose music from your library, or start from an artist, genre, or playlist while browsing. You can combine sources from your music servers and choose selection priorities, then keep listening as the upcoming queue refills and follows available artist connections. Fresh starts bring more variety, confident copies of the same recording avoid unnecessary repeats across servers, and available loudness metadata helps keep Radio tracks at a consistent level.

HifiMule now includes an **RPM for Fedora 44 on x86_64**, with its audio libraries bundled. On GNOME, setup guidance helps you enable AppIndicator when tray support is missing. RPM and DEB installations also start the background service when you sign in, so you can reach it without opening the main window first. This release restores Wayland mouse input and brings minimize, maximize, and close controls to the Linux window.

## v0.16.1 - 2026-09-27

On Windows, HifiMule's background service now starts when you sign in after a fresh installation, so it can watch for your devices without requiring you to open the app first. An uninstall now asks the service to finish its work and waits for it to close before removing its files.

This release also fixes the same-version uninstall option in the Windows installer. The MSI installer now sets the Start menu shortcut identity without the shortcut property warning.

## v0.16.0 - 2026-09-27

HifiMule now supports **Audiobookshelf**. You can add a Books or Podcasts library to the Server Hub, browse and search its contents, and listen directly on your computer. Books appear with their authors, series, and collections; Podcasts adds a Recent Episodes view so you can find unfinished episodes across shows. Audiobooks play in part order, and supported direct streams let you seek within a book part or episode. Your audiobook listening position is kept with Audiobookshelf.

You can also put books, authors, podcast shows, and individual episodes in your device basket. Separate audiobook and podcast folders keep them organized on the player, while per-server Auto-Fill settings and podcast retention help choose what to carry. The sync preview explains when a selected file cannot be used with the device profile, and large audio files now transfer without loading the whole file into memory.

A new **Search** tab finds artists, albums, and tracks in Jellyfin and Subsonic-compatible music libraries, and playlists can now start a listening session. This release also fixes Audiobookshelf search and podcast artwork, a crash when seeking a large file, and reopening the UI from the background service.

## v0.15.0 - 2026-09-20

HifiMule can now play music directly from your configured servers. You can play a track or a complete album, build and edit an upcoming queue, seek through supported sources, choose your audio output, and keep the essential controls close at hand in a **floating playback bar** while you browse. A separate Preview action lets you audition a full track and return to your main listening session without losing your place.

Listening now continues through the background service when you close the window, and reopening HifiMule reconnects to the same track, queue, and position. Your session is saved for a deliberately paused restore after relaunch, supported operating-system media controls work even with the window closed, and output loss pauses safely instead of moving sound to another speaker without permission.

The new always-available **Playback** destination brings together the current track, upcoming queue, and listening history. Album order and relative loudness are preserved where the source provides reliable metadata, the library navigation bar is more compact, and shutdown now coordinates playback with device syncs so active writes and session checkpoints finish safely.

## v0.14.0 - 2026-09-09

HifiMule now works with **Jellyfin 12** when legacy authentication is disabled. You can log in normally or reconnect with saved credentials, then browse your library, build Auto-Fill selections, manage playlists, sync music, and report plays without changing compatibility settings on your server.

Direct and transcoded downloads now use Jellyfin's supported authentication format while preserving the rest of the download URL. The same approach remains compatible with Jellyfin 10.8 through 12.0, so upgrading HifiMule does not require upgrading your server at the same time.

## v0.13.0 - 2026-07-13

Syncs are faster. HifiMule now prepares the next tracks from your servers while the current one is still being written to your device, instead of downloading and writing strictly one track at a time. On multi-server and Auto-Fill syncs a slow server no longer holds everything up, and the tracks you explicitly chose in a playlist or basket are written before any Auto-Fill filler. **Jellyfin** now runs through the same sync engine as your other servers, so every provider gets the same behavior.

You can also see how sync is performing. The basket now shows the average **read and write speeds** while a sync runs, and the log files are much easier to read, with entries stamped in plain local date and time instead of raw numbers.

This release also fixes a handful of rough edges: Auto-Fill tracks now keep their track numbers so filenames are numbered correctly, playlists are rewritten when you change your transcoding profile so their paths stay valid, the app reliably attaches to an already-running background service instead of starting a second one, and the basket no longer flickers as it updates.

## v0.12.0 - 2026-07-11

Auto-Fill is now much more flexible. Instead of just topping up free space, HifiMule can build a fill plan from your library, favorites, history, or playlists, with controls for size or listening-time goals, headroom, genre exclusions, track/album/artist fills, quality preferences, discovery, rotation, and seasonal or time-based rules. You can keep a stable core on the device while still making room for deeper cuts and less-played music.

Syncs behave better too: Auto-Fill now creates an `Autofill` playlist on the device, works when auto-sync starts from an existing playlist or basket, and no longer skips playlist-only work. Jellyfin Auto-Fill can finally draw from the full library, the sync stop button is fixed, existing syncs are shown instead of erroring, and the app no longer asks you to log in when it already has usable credentials.

Windows device detection now prefers WPD over MTP where available, and the interface got a small polish pass around the basket, Auto-Fill configuration, and status area. macOS releases are now packaged separately for Intel and Apple Silicon Macs so bundled `libmtp` dependencies match the runner architecture reliably.

## v0.11.1 - 2026-06-12

Building your basket and playlists is much faster now: you can **select many items at once** and act on them together. Hover over any row in the list view and a checkbox appears — tick a few, Ctrl/Cmd-click to toggle, or Shift-click to grab a whole range. A bar then lets you **add everything you picked to your basket or a playlist in one click**, instead of clicking every row.

Multi-select works across the library — artists, albums, and individual tracks, including album track lists, your Recently/Frequently Played history, and favorite tracks — as well as in the Tracks browse view. Your selection sticks while you scroll and load more, and clears automatically when you move on. It's fully keyboard- and screen-reader-friendly too.

This release also fixes a few rough edges in the Tracks view: duplicate tracks no longer slip into playlists, and the bulk "Add to basket" button now correctly waits for a device and server before it acts.

## v0.11.0 - 2026-06-10

HifiMule now works with more than one media server. A new **Server Hub** lets you set up several servers — any mix of Jellyfin, Subsonic, and Navidrome — switch between them with a click, and add or remove servers without reconfiguring the app or losing what's in your basket. Your basket can even hold music from several servers at once: items are grouped by server, and a sync sends each one back to the server it came from. Items from a server that isn't currently active simply show as locked until you switch back to it.

You can also give each server a **name and icon of your choice**, so you can tell them apart at a glance in the hub, the switcher, and your basket — instead of squinting at server types and URLs.

Behind the scenes, servers now have a stable identity that travels with your devices. A player you synced on one computer is recognized on another, and removing then re-adding the same server no longer forces a full resync.

This release also fixes a bug where renaming a Jellyfin playlist could fail on newer servers.

## v0.10.0 - 2026-06-08

You can now edit playlists right from HifiMule. A new playlist curation view lets you create a playlist, add or remove tracks, rename or delete it, and drag tracks into the order you want — with a live count of how many tracks it holds, how long it plays, and how much space it takes. You can also turn whatever is in your basket into a new playlist (or add it to an existing one) in a couple of clicks. Playlist editing works whether you're connected to Jellyfin or to a Subsonic/Navidrome server.

Browsing your library got better too. A new **Tracks** view shows your songs in a scrollable list that loads more as you go, with an A–Z strip for jumping around big collections. The grid/table view switch now works everywhere — every browse mode and every level you drill into.

This release also adds a **German** translation (joining English, French, and Spanish), fixes Jellyfin so artists and their tracks show up correctly under the album artist, and includes a round of visual polish.

## v0.9.1 - 2026-06-05

You can now cancel a running sync — a **Cancel Sync** button appears while a sync is in progress. Cancellation stops cleanly after the current file transfer and keeps the device marked for resume, so the next time you connect it picks up where it left off.

The sync preview now tells you *why* each file is being added or removed. Instead of a raw file count, you'll see a breakdown: "3 files — new selection, 1 file — bitrate increased, 2 files — device file missing". This makes it easy to understand large syncs at a glance and spot unexpected changes.

Labels across the basket and repair flow have been rewritten in plain language. "Manifest Dirty" is now "Repair needed", "Open Manifest Repair" is "Open sync repair", and "Sync Proposed" is "Basket changed — ready to sync". Clearing the basket now asks for confirmation. The repair modal is also fully translated into French and Spanish.

A bug where Navidrome/Subsonic devices incorrectly showed "sync not needed" even when files were pending is fixed.

## v0.9.0 - 2026-05-30

Subsonic and Navidrome users get a much better sync experience: devices can now auto-sync when connected, and auto-fill works in both sync previews and automatic syncs. Sync is also safer and more resilient: empty baskets can clean old HifiMule-managed files from a device, concurrent syncs are blocked, large-library preparation is steadier, and temporary server errors are retried instead of immediately failing the whole sync.

This release also improves lossless-friendly DAP syncing by avoiding unnecessary transcoding when originals are already compatible, adds clearer sync speed/preparation logging, improves genre size/count estimates, and stores server credentials in a local machine-bound encrypted vault.

## v0.8.4 - 2026-05-29

Fixed RPC error when synching a large playlist or genre.

## v0.8.3 - 2026-05-28

Synced filenames from Navidrome, Subsonic, and Jellyfin (without transcoding) now carry the correct track number prefix — `03 - Title.flac` instead of the previous `00 - Title.flac` for every track. Albums, playlists, and other collections added to the basket now show their approximate track count and total file size; if that data isn't already loaded, HifiMule fetches it from the server the moment you add the item.

## v0.8.2 - 2026-05-26

HifiMule now tracks the bitrate of every file it writes to your device and automatically re-downloads tracks when a higher-quality version appears on your server. If you manually delete a synced file from the device, the next sync preview detects the gap and adds it back to the download queue. A new "Force Sync" option in the sync button dropdown lets you wipe and re-download everything in one click. M4A/AAC tracks from Jellyfin now have their bitrate recorded correctly, so they benefit from the quality-upgrade check too. On macOS, files with accented or non-Latin characters in their name are no longer incorrectly treated as missing during the sync preview. The A–Z letter navigation bar on the Albums tab no longer disappears after switching to another tab and coming back, and the "Load More" button now works correctly when browsing by letter — you can page through large filtered results without losing the active letter.

## v0.8.1 - 2026-05-24

Added support for multilanguage with french and spanish translation.

## v0.8.0 - 2026-05-24

Device setup is much more flexible now. You can edit an already-managed device, change its name, icon, transcoding profile, music folder, or playlist folder, and HifiMule will clearly flag when the next sync needs cleanup/resync work. Playlists can now be written to their own folder, so Rockbox-style devices can use `Music` for tracks and `Playlists` for `.m3u` files.

Device profiles also got smarter. Rockbox, Garmin, generic MP3 players, modern DAPs, Sony Walkman players, car USB sticks, and audiobook/podcast devices now have better built-in presets with recommended folder defaults. Folder changes are safer too: HifiMule only cleans up files it owns, previews large cleanup work, and asks before removing many managed files.

## v0.7.0 - 2026-05-24

Favorites now browse naturally as Artists -> Albums -> Tracks, so you can sync favorite artists, favorite albums, or only the favorite tracks inside an album without accidentally pulling in more music than intended. Navidrome/OpenSubsonic users get better library parity too: supported servers can now show Recently Added, Frequently Played, and Recently Played, with more consistent album quick navigation.

Sync is safer and less noisy in this release. Single-track sync from Subsonic/Navidrome libraries now resolves the selected song correctly, device-format rules are enforced before files are written, incompatible or unconfirmed transcoding is skipped with warnings instead of producing unplayable files, and USB cleanup no longer fails just because a managed file was already deleted.

## v0.6.0 — 2026-05-22

Eight browse modes are now available in the Library Browser: Artists, Albums, Playlists, Genres, Recently Added, Frequently Played, Recently Played, and Favorites. A compact tab bar at the top switches between them — only modes your server supports are shown. Genres can now be added to the sync basket as a single item; HifiMule resolves the full track list at sync time and removes duplicates automatically. Track cards in Frequently Played show the server play count, and Recently Played cards show the last-listened date. 

## v0.5.6 - 2026-05-20

Rockbox scrobbling works again with the current `.rockbox/playback.log` format. HifiMule now reads the newer Rockbox log location, keeps compatibility with older `.scrobbler.log` files, matches plays against the files HifiMule synced to the device, and reports completed listens to Jellyfin using playback-session events. This should mean fewer missed scrobbles, fewer incorrect track matches, and more reliable Jellyfin play counts after listening on a Rockbox device.

## v0.5.5 — 2026-05-15

Deletes now work correctly when syncing to Garmin smartwatches and other MTP devices — tracks and playlists removed from the basket are actually removed from the device. Android phones connected in charge-only (USB charging) mode no longer show a broken Initialize button; the app waits silently until the user switches to file-transfer mode. Connecting to devices with large music libraries (smartphones) is faster because the folder scan is now triggered on demand instead of upfront.

## v0.5.4 — 2026-05-13

HifiMule now syncs music to Garmin smartwatches (Forerunner, Fenix, Venu, Vivoactive). A bundled device profile selects the right audio format automatically — MP3 and AAC pass through directly, everything else is transcoded to MP3 320 kbps. A crash that could occur when connecting unrecognised MTP devices is fixed, and macOS notification delivery is now reliable. Release builds are code-signed, which removes the Gatekeeper prompt on macOS 13+.

## v0.5.1 — 2026-05-11

HifiMule now runs on macOS. The daemon starts automatically at login, MTP devices (phones, DAPs) connect and sync reliably via libmtp, and the app no longer shows a Dock icon. Read-only volumes such as mounted disk images are silently skipped and will no longer trigger the "unrecognized device" prompt.

## v0.4.2 — 2026-05-10

MTP device connection is more reliable on Windows. WPD `device.Open()` now retries on transient errors, and the init liveness probe for MTP no longer triggers a full recursive storage walk.

## v0.4.1 — 2026-05-10

Auto-sync now fires reliably when a device is connected, even if the app was never opened after pairing. Jellyfin playlists are correctly written to the device as `.m3u` files in both manual and auto-sync modes. The login screen shows the detected server type (Jellyfin / Subsonic) before you submit, and a logout button is now accessible directly from the main view.
