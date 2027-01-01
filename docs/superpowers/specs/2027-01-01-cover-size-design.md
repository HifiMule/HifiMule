# Maximum cover size: design

Status: approved on 2027-01-01. Lines marked **(call)** were decided by the author of this document, not by the user.

## Why

A user of an old player with Rockbox reports that large embedded covers make skipping between songs slow: about
1 MB of a 5 MB song is its cover, and the player locks up while it loads. Resolution matters as much as weight,
because scaling is slow on these processors. Covers over 8 MiB are skipped during sync. They ask for something
near 150 × 150.

## Goals

- A device profile can set the largest cover embedded in audio files: off, 128, 256, 512 or 1024 pixels.
- It is 128 by default when the profile converts audio, off otherwise.
- A cover already within the size is left exactly as it is.
- It applies to copied files as well as converted ones. Audio is never re-encoded for the sake of a cover.
- A converted track that has no cover gets the server's.
- The folder thumbnail option gets its own maximum size, where the size can be chosen.

## Not goals

- No free-form size and no quality setting.
- No added cover for a copied file that has none. **(call)**
- No full recopy of anyone's library on upgrade.
- No removal of secondary pictures (back cover, artist). **(call)**

What would make this a failure: a file copied to the device with damaged audio, or with lost tags, ratings or
chapters; or a track that no longer syncs because of its cover.

## Approaches

| Approach | For | Against |
| --- | --- | --- |
| **`lofty` tag library (picked by the user)** | Changes only tags; one API for MP3, MP4, FLAC, Ogg, Opus | New dependency; its tracker lists cases where tags are lost on save |
| FFmpeg repackaging | No new dependency | Rebuilds the file; uncommon tags can be lost; Ogg and Opus covers need special handling |
| Extend `id3`/`mp4ameta` and write FLAC and Ogg | Reuses tested code for two formats | Most work; our own file-format code to maintain |

The known `lofty` problems are why every rewrite is verified (below).

## Embedded covers

### Setting

- New optional top-level field of a profile: `embeddedCoverMaxSize`, one of `0` (off), `128`, `256`, `512`, `1024`.
  Any other value is refused when a profile is read or saved.
- **Absent means the default**: 128 if `deviceProfile.TranscodingProfiles` has an entry, otherwise 0. The bundled
  `device-profiles.json` therefore does not change, and existing custom profiles that convert also get 128.
- It stays outside `deviceProfile`, so it does not enter the audio fingerprint. Changing it, or upgrading, does not
  mark devices as needing a rewrite. It applies to tracks as they are added or updated, and to all on a full sync.
- A custom profile that keeps originals can set a size. The sync must then receive the size even though
  `load_selected_transcoding_profile` returns none. The built-in passthrough stays off.
- The size is read once when a sync starts, in both manual and automatic sync.

### Where it happens

On the staged file on the computer, before it is queued for the device, on every kind of device. The recorded file
size is the final one.

- **Copied and server-converted files:** one step after download and audiobook tagging, with the checks under Safety.
- **Locally converted files:** the encoder receives the size and reduces pictures as it copies them from the source,
  whatever the source format. Nothing is rewritten, so there is nothing to compare. **(call)**
- **Adding the server's cover** is the same step for both kinds of conversion, run last, with the checks.

Formats: MP3, M4A/M4B/MP4, FLAC, Ogg Vorbis, Opus. Other formats pass unchanged, without a warning. **(call)**

### What it does to pictures

- Each embedded picture whose width or height exceeds the size is scaled to fit, keeping its proportions, and stored
  as a baseline JPEG, quality 85, transparency on white. Type and description are kept. **(call)**
- If every picture fits, the file is not rewritten at all.
- Input limits are 32 MiB and 50 million pixels per picture, with one picture decoded at a time. **(call)**
- JPEG, PNG and WebP can be read; WebP is a feature of the `image` crate that the interface already uses. **(call)**
- A picture that is over the limits, damaged or of another type is kept as it is in a copied or server-converted file,
  with one warning per album. **(call)**

### Adding the server's cover

- Only for converted tracks (by the server or locally) with no embedded picture, when the size is not off.
- For music, the album's cover first, then the track's own. Albums need one download instead of one per track, which
  matters with Jellyfin, where a track's cover id is its own. Podcasts and audiobooks use the show's or book's. **(call)**
- Full sync, Auto-Fill and some Jellyfin tracks carry no cover id today. When it is missing, look up the album, or the
  track and then its album if the album is unknown, once per album. "No cover" means this lookup found none.
- Goes through `MediaProvider`, never a server-type test. Embedded as the front cover, within the size.
- Lookups, downloads and reduced covers are reused within a sync, failures included. 30-second timeout.
- No cover on the server: nothing happens, no warning. A failed lookup or download: one warning per album, and the
  tracks sync without.
- An audiobook split into chapters carries the cover on every part (changed on 2027-01-01 at the user's request; it was
  on the first only). With the size off, large originals are repeated up to 16 MiB in all.

### Safety

Changed on 2027-01-01, at the user's request: what is wrong with a file is written to the log only. Below and above, "a
warning" about a file means a line in the log. Only a failed lookup or download still warns at the end of the sync.

1. Work on a copy beside the staged file. Its bytes count in the staging reservation, which is asked for only when a
   rewrite is needed. If the copy cannot fit under the staging limit (2 GiB by default), the file syncs unchanged with a
   warning. **(call)**
2. Reopen the result and compare it with the original: audio packets must be identical, and all tags except pictures
   must be equal, chapters, ratings and unknown frames included. Use readers other than `lofty` where the project has
   them (`id3`, `mp4ameta`, FFmpeg).
3. Replace the staged file only if everything matches. Otherwise sync it as it was, with a warning naming the track.

A cover problem never fails a track or stops a sync. Cancelling stops this step like the others.

Local conversion currently fails when embedded covers exceed 16 MiB. With a size set, it must no longer fail for that
reason: the cover is reduced instead. One that cannot be read or is over the input limits is kept if the total stays
within 16 MiB, otherwise dropped with a warning. With the option off, behaviour stays as it is today.

**First task of the plan:** test `lofty` 0.26 against fixtures for all five formats, including ID3v2.3, chapters, POPM,
TXXX, freeform MP4 atoms, and files with ID3v1 and APE tags. If ordinary files often fail the comparison, stop and
return to the user with the results before building the rest.

Result, 2027-01-01, `lofty` 0.26.0, a 600 × 600 PNG replaced by a 128 × 128 JPEG:

| File | Outcome |
| --- | --- |
| MP3, ID3v2.3 and ID3v2.4 with chapters, POPM, PRIV, TXXX, an unknown frame, ID3v1 and APE | Everything kept |
| MP3, POPM without a counter | Everything kept |
| MP3, ID3v2.2 | Refused: `lofty` cannot write this version. The file syncs unchanged |
| M4A, and M4B with a chapter track and list: repeated artist, `tmpo`, `rtng`, freeform atom | Everything kept |
| FLAC, Ogg Vorbis, Opus: repeated `ARTIST`, unknown key | Everything kept |

Changed later the same day: real MP3 files were refused, for a comment whose language is not three letters, and for more
than 1024 empty bytes between the tag and the audio. MP3 tags are now written by `covers/id3v2.rs`, which copies all
frames but the pictures as they are. `lofty` still reads them.

`lofty` fills the room of a smaller MP4 tag with padding, so the old tag list is removed first, then the new one is written. It
also widens whole numbers (`tmpo`, `rtng`, `cpil`), so their bytes are given back to it from the original; without this, most
M4A files would be refused. It reads a whole MP4 or Ogg file into memory: those over 512 MiB are left unchanged, with a warning. **(call)**

## Folder thumbnails

| Output | Size |
| --- | --- |
| `folder.jpg`, also used directly by KDE and GNOME | The chosen maximum: 128, 256, 512 or 1024 |
| Windows icon, macOS icon | 256, not adjustable |

- The default is 512, replacing today's fixed 500. **(call)** Images are never enlarged for `folder.jpg`.
- Set per device beside the thumbnail option, and as a default in the profile (`defaultFolderArtworkMaxSize`) used
  when a device is created, like the option itself.
- Windows and macOS icons are made from the downloaded image, not from a smaller `folder.jpg`. If only `folder.jpg` is
  at hand (an icon being repaired), use that.
- The same 32 MiB and 50-million-pixel limits replace 8 MiB and 16 million, so large covers stop being skipped.
- When the size was changed, a `folder.jpg` that HifiMule made and nobody modified is replaced the next time its folder
  is touched by a track update or a full sync. The record gains the size used; a record without one counts as 512, so
  an upgrade rewrites nothing. Files the user made or changed are kept. **(call)**
- If the new image cannot be fetched or published, the old one stays. Publishing needs care: `publish_artwork` refuses
  to overwrite.
- Audiobookshelf requests ask for `width=500` today; they must ask for enough for the chosen size, and at least 256
  for icons.

### Storage and compatibility

`FolderArtwork` refuses unknown fields, so an older HifiMule could not read a manifest with a new field inside it.
Store the size in a separate optional manifest field, `folderArtworkMaxSize`, added to the codec too. In RPC it appears
as `folderArtwork.maxSize`.

## RPC

- `device_profiles.list`, `get`, `create`, `update`, `clone`: the two new profile fields. `device_profiles.constraints`
  returns the sizes and the default cover size for profiles that convert and for those that do not, so the interface does
  not repeat the rule, including for a new profile.
- `device_initialize` and `device_update_manifest` accept `folderArtwork.maxSize`; device state returns it. Omitting it
  keeps the current value.
- Invalid sizes are refused with the existing invalid-parameter error.

## Interface

Profile editor, in the audio part:

    Maximum cover size   [ 128 × 128            v ]
    Larger covers are reduced in the audio files. Smaller ones are kept.
    Converted tracks without a cover get the server's.

Choices: Keep original size, 128 × 128, 256 × 256, 512 × 512, 1024 × 1024. Until the user picks one, it follows the
conversion mode, and the field is not written to the profile. System profiles show it read-only.

Profile editor (folders part) and device settings, shown only when the thumbnail box is ticked:

    [x] Add thumbnail
        Maximum size     [ 512 × 512            v ]
        Applies to folder.jpg. Windows and macOS folder icons keep their own size.

Existing hints that mention 500 pixels are corrected. All text in English, French, Spanish and German. A hint says that
a changed size reaches existing tracks as they are updated, or all at once with a full sync.

## Tests

- Failing tests first. Per format: reduced, already small (byte-identical file), none, several pictures, over the limits,
  corrupt picture, and a rewrite that fails the comparison.
- Sync: copied, server-converted and locally converted tracks; server cover downloaded once per album, also in a full
  sync and with Auto-Fill; no room for the copy; failed fetch;
  cancellation; final size recorded; no device marked for rewrite by an upgrade or a changed size.
- Profiles: default by conversion, explicit off, originals with a size, invalid value, clone.
- Folder thumbnails: each size, icon quality at 128, replacement after a change, user files kept, old manifest read.
- Interface: both screens driven by role and name, with German text; snapshots reviewed one by one.

## Documentation

API contracts, daemon data models, daemon architecture, sharing device profiles, Audiobookshelf implementation (it cites
500 pixels), and third-party notices if the dependency requires it.

## Left to the builder

Module names, how the comparison is coded, cache structure, where the blocking work runs, exact wording of texts.
