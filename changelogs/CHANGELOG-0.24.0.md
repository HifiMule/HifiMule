# HifiMule 0.24.0

Release date: 2027-01-02

## Highlights

- **Native interface**: The window is now drawn by a native program instead of a hidden web browser, and takes 54 MB with a large library open instead of 265–273 MB (measured on macOS, without the background program).
- **iPods with Apple's own software (alpha)**: Sync music, playlists, podcasts, audiobooks and covers into the iPod's own library, without iTunes, and report its plays to your server.
- **Smaller covers for older players**: Choose the largest cover kept inside audio files, and the size of folder thumbnails.
- **Sync fixes**: Syncing works again when the music folder is left empty, and saving a snapshot to server playlists no longer freezes HifiMule.

## Before you upgrade

- **macOS 13 is the new minimum.**
- Servers, passwords, playback data, device profiles and everything on your devices are kept. Three things are not: a basket that was never saved to a device, a language chosen by hand (the language of your system is used), and snapshots still waiting to be sent to a server. If they matter, connect the device once and send the pending saves with 0.23.0 first.
- On macOS and Linux, choose **Quit** in the tray menu once after the upgrade, so that the new background program starts.
- On Windows, upgrade with the same kind of installer as before (MSI or setup program).
- A device whose manifest is still the old uncompressed `.hifimule.json` is refused. Open it in 0.23.0 and save its device settings once.

---

## Added

### iPods with Apple's own software (alpha)

**This writes to the music library of your iPod, and has been used on one real iPod so far: a 60 GB iPod video (model A147), on macOS.** Other models, Windows and Linux have not been tried. Use an iPod whose content you can put back. iPhone and iPod touch are not supported.

- Choose **Apple (alpha)** as the **Device mode** when you initialize an iPod or in its settings. It is offered only for iPods that HifiMule recognizes.
- Copy music, playlists, podcasts and audiobooks into the iPod's own library. Music and playlists of other programs stay, and plays and ratings of existing entries are kept.
- Keep a copy of the library from before the first change on the iPod, as `iTunesDB.before-hifimule`, and put the library back at the next sync if a write was interrupted.
- Show covers on the iPod, in the sizes of its model.
- Report the songs played on the iPod to the server they came from. Podcasts and audiobooks are not reported.
- Three device profiles: **Apple iPod** (AAC 256 kbps), **Apple iPod — AAC 128 kbps** and **Apple iPod — Apple Lossless**. Formats the iPod plays are copied as they are, within the limits of the profile.
- Write the model, firmware and library format of each connected iPod to `daemon.log` for bug reports, without its serial number. The README tells how to copy them.

### Native interface

- Replace the web-based interface with one drawn by [CPUI](https://github.com/DEEIX-AI/cpui), with the same servers, library, basket, devices, auto-fill, playlists, playback, queue, radio and snapshots. WebView2 and WebKitGTK are no longer needed.
- Reach everything with the keyboard, announce changes to screen readers, and respect the reduced motion setting of the system.
- Follow the language of the system: English, French, Spanish or German.

### Cover sizes

- Set **Maximum cover size** in a device profile: 128, 256, 512 or 1024 pixels, or the original size. It is 128 for profiles that convert audio, and off for the others. Larger covers are reduced inside the files, without touching the audio.
- Give converted tracks that have no cover the one of the server.
- Set **Maximum thumbnail size** for the images in folders.

### Device mode

- Choose between **Standard**, **Rockbox** and **Apple (alpha)** when you set up a device. Rockbox replaces the switch that maintained its database; existing settings are kept.

---

## Changed

- HifiMule is now licensed under GPL-3.0-or-later instead of GPL-2.0.
- Starting a sync when a device connects, and sending its playback history, must now be allowed on each computer. A device can no longer turn them on by itself.
- Warn before sending a password to a server over unencrypted HTTP.
- Convert a file on your computer when a server sends the original instead of the format that was asked for.
- New logo and program icons.

---

## Fixed

- Fix every music transfer failing with "Cannot resolve configured music folder" when the music folder was left empty.
- Fix HifiMule freezing when a snapshot was saved to server playlists.
- Fix the size gauge of the basket jumping up while tracks are added for devices that convert audio.
- Fix the settings of a selected device being changed while another one was set up.

---

## Internal

- Build the installers with cargo-packager and nfpm, check every package before it reaches the draft release, and test clean installs and upgrades from 0.23.0.
- Use `rpodlib` to read and write the iPod library, and `lofty` to change covers.
- Limit the size of server answers, tighten the permissions of the data folder on macOS and Linux, and refuse requests from web pages in the daemon.
- Pin GitHub Actions to verified commits, enable Dependabot for them, and retry failed jobs once.
- Rewrite the architecture pages and the development guide for the new interface, and replace the screenshots.
