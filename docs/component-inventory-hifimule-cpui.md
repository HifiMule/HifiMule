# Component inventory — HifiMule interface

**Part:** `hifimule-cpui` | **Last Updated:** 2027-01-01 | **Workspace version:** 0.23.0

What each file is for. How they work together is in the
[architecture of the interface](./architecture-hifimule-cpui.md). The descriptions are the first lines of the
files themselves, in `hifimule-cpui/`.

## Screens — `src/screens`

Each draws state and pushes the `Action`s the user asked for. None calls the daemon.

| File | Role |
| --- | --- |
| `autofill.rs` | The dialog that sets how a server fills the device. |
| `basket.rs` | The basket panel: what is chosen, whether it fits, and the device it goes to. |
| `curation.rs` | A playlist being changed: its artists beside its albums, and its tracks below. |
| `device.rs` | The dialogs of one device: setting it up, its settings, and looking through its music. `artwork_size()`, the size of thumbnails, is shared with the profiles. The device mode is chosen here; Apple is listed for iPods only; it hides the folders, the reconciliation and the images, which an iPod does not use, and picks the profile "Apple iPod" when files would be copied as they are. |
| `library.rs` | The library panel: browse tabs, search, path, A–Z bar, and the grid or list of items. |
| `login.rs` | The form that signs in to a server, in a window of its own at first and in a dialog later. |
| `player.rs` | The playback bar: what plays, the buttons that change it, and the choice of an output. |
| `playing.rs` | What is shown in place of the library: the queue, what was heard, and what a radio does. |
| `playlists.rs` | Adding items to a playlist: one of the server's, or a new one. |
| `podcasts.rs` | Podcast shows and episodes. |
| `profiles.rs` | The manager of device profiles: the list at the left, the profile picked beside it. `covers()` is the size of covers in audio files. |
| `radio.rs` | The settings of the radio. |
| `repair.rs` | The side panel that shows where a device and its record differ. |
| `servers.rs` | The servers: which one is browsed, their settings, and their removal. |
| `shutdown.rs` | What the window shows while the daemon quits. |
| `snapshots.rs` | Saving what is listened to, and what is shown in place of the queue: what was saved. |
| `splash.rs` | Shown while the daemon is found or started, and when that fails. |
| `sync.rs` | The basket panel while a sync is under way, and what has to be confirmed before one. |
| `tracks.rs` | The Tracks mode: artists beside albums, and their tracks below. |
| `tray.rs` | How to get a tray icon on GNOME, which shows none by itself. |

## Shared pieces — `src/widgets`

| File | Role |
| --- | --- |
| `failure.rs` | What went wrong, where it did. |
| `fold.rs` | A section under a title that folds and unfolds it. |
| `item_row.rs` | A row that stands for an item, wherever items are listed one under the other. |
| `long_button.rs` | Buttons for a narrow panel. CPUI never breaks the words of a button, and what is short in English can be twice as long in German. |
| `media_card.rs` | One item in the grid: artwork, the buttons over it, and its title. Its buttons and menu are those of a row in the list as well. |
| `play_buttons.rs` | The buttons beside an item that play it. |
| `press.rs` | What can be pressed with the keyboard as well, where CPUI has only a surface to click. |

## State — `src/state`

Plain data and rules, without drawing and without the network. Most unit tests are here.

| File | Role |
| --- | --- |
| `autofill.rs` | Setting up how a server fills what is left of a device. |
| `basket.rs` | What is chosen for syncing, in the order it was added. |
| `capacity.rs` | Whether what is chosen fits on the device, and how much of it is a safety reserve. Until the daemon has measured a selection, files of unknown size count for nothing. |
| `curation.rs` | A playlist being changed: what it holds, and what of it is shown. |
| `description.rs` | The descriptions of podcasts, which come from anywhere as plain text or as HTML. Only words, simple emphasis, lists and web links are kept. |
| `devices.rs` | The devices the daemon sees, and what it says of the one chosen. |
| `estimate.rs` | The daemon's estimate of what a selection takes on the device, kept while it holds. What was measured keeps its size when something is added. |
| `feedback.rs` | What the user thinks of the track that plays, as its server keeps it. |
| `keeper.rs` | Saves the basket to its device, a moment after the last change and one save at a time. |
| `library.rs` | The browsed library: which list is shown, how it was reached, its pages, and what is loading. |
| `login.rs` | Signing in to a media server. |
| `manager.rs` | The manager of device profiles: which one is shown, and what is being changed in it. |
| `numeric.rs` | Numbers as they are typed. What was typed is judged, not what it would be read as. |
| `player.rs` | The playback bar: what it tells of the session, and what the user is doing with it. |
| `podcasts.rs` | Podcast shows and episodes. |
| `profiles.rs` | Device profiles: what a device can play, and how the rest is converted for it. |
| `queue.rs` | The queue as it is shown: what comes next and what was heard, each a page at a time. |
| `radio.rs` | What a radio picks its music from, as the user sets it. |
| `repair.rs` | Where a device and what is recorded of it differ, after a sync that was interrupted. |
| `saves.rs` | Saving what is listened to: one request at a time, kept on this computer until it is known what came of it. |
| `scan.rs` | Looking through the music that is already on a device that was just set up. |
| `selection.rs` | Rows checked in a list, for an action on all of them. |
| `servers.rs` | The servers the daemon knows, and how each is called and pictured. |
| `session.rs` | What the daemon plays, as it tells it, and how far that can be trusted. |
| `setup.rs` | Setting up a device, and changing the settings of one: both fill in the same form. |
| `shutdown.rs` | What is known of the daemon while it quits. |
| `snapshots.rs` | What was saved, as it is looked through, and what is made of it: playlists on its servers, or the basket of a device. |
| `sync.rs` | A sync from the press of the button to what came of it. |
| `tracks.rs` | The Tracks mode: every artist and album, and the tracks of those picked. |
| `wire.rs` | What the daemon answers when it is asked to browse, and the items made of it. |

## Application — `src/app`

Joins the two: `receive.rs` applies what the workers bring, `act.rs` what the user does.

| File | Role |
| --- | --- |
| `act.rs` | What each request of the user does. |
| `announce.rs` | What a screen reader is told without being asked. CPUI announces its toasts and nothing else, so what the window says elsewhere becomes one too, for those who cannot see it change. |
| `autofill.rs` | Setting up how a server fills the device. |
| `curation.rs` | Changing a playlist of the server selected. |
| `desk.rs` | The device chosen: what the daemon says of it, and its basket. |
| `draw.rs` | The main window. |
| `player.rs` | What the daemon plays: following it, and giving it commands. |
| `queue.rs` | Reading the queue and changing it. |
| `radio.rs` | Setting what a radio picks its music from, and starting it. |
| `receive.rs` | What the workers bring back, and what follows from it. |
| `repair.rs` | Repairing what is recorded of a device after a sync that was interrupted. |
| `setup.rs` | Setting up devices, their settings and profiles, and looking through the music they have. |
| `snapshots.rs` | Saving what is listened to, looking through what was saved, and making something of it. |
| `sync.rs` | Starting a sync, following it, and what it leaves behind. |

## Around the window — `src/shell`

| File | Role |
| --- | --- |
| `activation.rs` | One UI at a time: a second launch asks the first to come forward and exits. |
| `comfort.rs` | What the system was told about the person in front of it: CPUI does not read this. |
| `launch.rs` | Starts the daemon that ships beside the UI, detached from the UI process. |
| `log.rs` | `ui.log`, for release builds where nothing reads standard output. |
| `startup.rs` | Finds or starts the daemon, and stays bound to the instance it verified. |
| `test_support.rs` | A daemon double on a real loopback socket, for the client's tests. |
| `tray_support.rs` | Whether this desktop can show the daemon's tray icon. GNOME needs an extension for it. |

## Tests — `tests`

| File | Role |
| --- | --- |
| `autofill.rs` | Setting up how a server fills the device. |
| `basket.rs` | The basket panel, with a device that keeps what is chosen. |
| `browsing.rs` | What the library shows, from one browse mode to the next, without a window. |
| `connecting.rs` | Servers, signing in to them, and quitting. |
| `curation.rs` | Changing a playlist. |
| `devices.rs` | Setting up devices, their settings and profiles, and looking through their music. |
| `flows.rs` | Connecting, browsing and quitting, through the real screens. |
| `hostile_images.rs` | A cover comes from a media server that may be hostile: a small file must not cost much memory. |
| `hover.rs` | What lies under the pointer stays readable. |
| `keyboard.rs` | Without a mouse, without seeing the window, and without movement. |
| `looks.rs` | Reference images. Text is drawn differently by each system, and these were recorded on macOS: `CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks` records them again. |
| `playing_bar.rs` | The playback bar, and the buttons that start something. |
| `podcasts_view.rs` | Podcast shows, their episodes, and what their descriptions may hold. |
| `queue_page.rs` | What is shown in place of the library: the queue, what was heard, and the state of a radio. |
| `radio_settings.rs` | What a radio picks its music from. |
| `readme.rs` | Draws the images of the README. Ignored by default. |
| `repair.rs` | Repairing a device after a sync that was interrupted. |
| `screens.rs` | Starting, retrying and the library through the whole window. |
| `small_windows.rs` | The smallest window there is, in the languages with the longest words. |
| `snapshots.rs` | Saving what is listened to, looking through what was saved, and making something of it. |
| `sync.rs` | A sync from the press of the button to what came of it. |
| `tracks_view.rs` | The Tracks mode: artists and albums above, their tracks below. |
