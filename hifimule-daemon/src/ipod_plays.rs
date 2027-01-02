//! Reports what was played on an iPod to the servers. New plays first go into a queue on this computer, so that
//! neither unplugging the iPod nor a server that is away loses or repeats one.
use crate::db::{Database, ServerConfig, WaitingPlay};
use crate::device::DeviceManifest;
use crate::device::apple_plays;
use crate::providers::{MediaProvider, ProviderError, ScrobbleRequest, ScrobbleSubmission};
use crate::scrobbler::ScrobblerResult;
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// More at once is damage, not listening.
const MOST_PLAYS: u32 = 1000;
/// 2001: before the first iPod, its clock was not set.
const FIRST_IPOD: i64 = 978_307_200;
/// After so many songs in a row that failed, or one that took so long, a server is left alone until next time.
const FAILURES: usize = 3;
const SILENCE: Duration = Duration::from_secs(2);
const ANSWER: Duration = Duration::from_secs(20);
/// A server without its music disk says that it does not have a song, and so does a proxy without its server.
/// Only after so many connections is the song believed to be gone.
const MOST_ATTEMPTS: u32 = 30;

/// Takes over the plays since last time. Returns how many, and what went wrong.
pub fn collect(
    db: &Database,
    root: &Path,
    manifest: &DeviceManifest,
    now: i64,
) -> Result<(usize, Vec<String>)> {
    // Two connections in a row must not both see the same plays as new.
    static COLLECTING: Mutex<()> = Mutex::new(());
    let _collecting = COLLECTING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let plays = apple_plays::read(root, manifest)?;
    let mut problems = Vec::new();
    if let Some(problem) = &plays.problem {
        problems.push(format!(
            "The play counts of the iPod cannot be used: {problem}"
        ));
    }
    let servers = db.list_servers()?;
    let remap = db.server_id_remap();
    let server = |id: Option<&String>| match id {
        Some(id) => {
            let id = remap.get(id).unwrap_or(id);
            find(&servers, id).map(|_| id.clone())
        }
        // From before servers were recorded: with several, there is no telling.
        None => match &*servers {
            [only] => Some(only.server_id.as_ref().unwrap_or(&only.id).clone()),
            _ => None,
        },
    };
    let device = &manifest.device_id;
    let before = db.counted_ipod_plays(device)?;
    // What the iPod is to remember. Plays for a server this computer does not know are left to another one.
    let mut counted: BTreeMap<u64, u32> = BTreeMap::new();
    let (mut waiting, mut stale) = (Vec::new(), false);
    for heard in &plays.heard {
        let known = heard
            .counted
            .max(before.get(&heard.track).copied().unwrap_or(0));
        let mut total = known;
        if let Some(server_id) = server(heard.server_id.as_ref()) {
            if heard.total > known {
                total = heard.total;
                let new = total - known;
                if new > MOST_PLAYS {
                    problems.push(format!("'{}' has {new} new plays: ignored", heard.title));
                } else {
                    waiting.extend((0..new).rev().map(|back| WaitingPlay {
                        id: 0,
                        server_id: server_id.clone(),
                        item_id: heard.item_id.clone(),
                        title: heard.title.clone(),
                        artist: heard.artist.clone(),
                        album: heard.album.clone(),
                        played_at: played_at(heard, back, now),
                        attempts: 0,
                    }));
                }
            } else if plays.problem.is_none() {
                // An older library was put back, or a sync went on without counts it could not read.
                if heard.total < known {
                    let (title, total) = (&heard.title, heard.total);
                    crate::daemon_log!("[iPod] '{title}' had {known} plays and now has {total}");
                }
                total = heard.total;
            }
        }
        stale |= total != heard.counted;
        counted.insert(heard.track, total);
    }
    db.add_ipod_plays(device, &counted, &waiting)?;
    if stale && let Err(error) = apple_plays::remember(root, &counted) {
        crate::daemon_log!("[iPod] The plays are only remembered on this computer: {error:#}");
    }
    Ok((waiting.len(), problems))
}

/// For the connection of an iPod, which goes on whatever happens here. Returns what went wrong.
pub async fn collect_logged(
    db: std::sync::Arc<Database>,
    root: std::path::PathBuf,
    manifest: std::sync::Arc<DeviceManifest>,
) -> Vec<String> {
    let now = chrono::Utc::now().timestamp();
    let work = tokio::task::spawn_blocking(move || collect(&db, &root, &manifest, now));
    match work.await.unwrap_or_else(|error| Err(error.into())) {
        Ok((new, problems)) => {
            crate::daemon_log!("[iPod] New plays: {new} {problems:?}");
            problems
        }
        Err(error) => {
            crate::daemon_log!("[iPod] The plays cannot be read: {error:#}");
            vec![format!("The plays on the iPod cannot be read: {error:#}")]
        }
    }
}

/// The iPod only tells when a song was played last. Those before ended at least its length earlier.
fn played_at(heard: &apple_plays::Heard, back: u32, now: i64) -> i64 {
    let last = if heard.last_played < FIRST_IPOD {
        now
    } else {
        heard.last_played.min(now)
    };
    last - i64::from(back) * heard.seconds.max(1)
}

fn find<'a>(servers: &'a [ServerConfig], id: &str) -> Option<&'a ServerConfig> {
    servers
        .iter()
        .find(|server| server.server_id.as_deref() == Some(id) || server.id == id)
}

/// Sends what waits from this device to its servers, until `is_stopping`: the rest keeps.
pub async fn report(
    db: &Database,
    device: &str,
    problems: Vec<String>,
    is_stopping: impl Fn() -> bool,
) -> ScrobblerResult {
    let mut result = ScrobblerResult {
        device_id: device.to_owned(),
        errors: problems,
        ..Default::default()
    };
    if let Err(error) = report_all(db, device, &is_stopping, &mut result).await {
        result.errors.push(format!("{error:#}"));
    }
    result.total_scrobbled = db.get_scrobble_count(device).unwrap_or(0);
    result
}

async fn report_all(
    db: &Database,
    device: &str,
    is_stopping: &impl Fn() -> bool,
    result: &mut ScrobblerResult,
) -> Result<()> {
    let mut by_server: HashMap<String, Vec<WaitingPlay>> = HashMap::new();
    for play in db.waiting_ipod_plays(device)? {
        by_server
            .entry(play.server_id.clone())
            .or_default()
            .push(play);
    }
    let servers = db.list_servers()?;
    for (id, plays) in by_server {
        let Some(server) = find(&servers, &id) else {
            continue;
        };
        result.total_entries += plays.len();
        match crate::server_manager::connect_provider_for(server).await {
            Ok(provider) => send(db, device, provider.as_ref(), plays, is_stopping, result).await?,
            Err(error) => {
                result.failed += plays.len();
                result
                    .errors
                    .push(format!("The server cannot be reached: {error}"));
            }
        }
    }
    Ok(())
}

enum Sent {
    Counted,
    /// The server does not have the song, or says so while it is not well.
    Missing,
    Failed(String),
    /// Counted by another connection of this iPod.
    Gone,
}

async fn send(
    db: &Database,
    device: &str,
    provider: &dyn MediaProvider,
    plays: Vec<WaitingPlay>,
    is_stopping: &impl Fn() -> bool,
    result: &mut ScrobblerResult,
) -> Result<()> {
    // One song the server stumbles over must not hold up the others.
    let (mut skipped, mut failures) = (HashSet::new(), 0);
    for play in plays {
        if is_stopping() {
            break;
        }
        if skipped.contains(&play.item_id) {
            continue;
        }
        let asked = std::time::Instant::now();
        match send_one(db, device, provider, &play).await? {
            Sent::Counted => {
                failures = 0;
                result.submitted += 1;
                db.record_scrobble(
                    device,
                    &play.artist,
                    &play.album,
                    &play.title,
                    play.played_at,
                )?;
            }
            Sent::Gone => {}
            Sent::Missing => {
                skipped.insert(play.item_id.clone());
                result.unmatched += 1;
                crate::daemon_log!("[iPod] The server does not have '{}'", play.title);
            }
            Sent::Failed(error) => {
                skipped.insert(play.item_id.clone());
                result.failed += 1;
                result
                    .errors
                    .push(format!("'{}' could not be reported: {error}", play.title));
                failures += 1;
                if failures == FAILURES || asked.elapsed() >= SILENCE {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// A play leaves the queue before it is sent and comes back if the server surely did not count it: when in doubt,
/// one play too few is better than one too many.
async fn send_one(
    db: &Database,
    device: &str,
    provider: &dyn MediaProvider,
    play: &WaitingPlay,
) -> Result<Sent> {
    let silent = || ProviderError::Http {
        status: None,
        message: "the server does not answer".into(),
    };
    let later = WaitingPlay {
        attempts: play.attempts + 1,
        ..play.clone()
    };
    // Shows that the server answers and still has the song, without any doubt about a play.
    let song = tokio::time::timeout(ANSWER, provider.get_song(&play.item_id)).await;
    if let Err(error) = song.unwrap_or_else(|_| Err(silent())) {
        if !db.take_ipod_play(play.id)? {
            return Ok(Sent::Gone);
        }
        let missing = matches!(error, ProviderError::NotFound { .. });
        if !missing || later.attempts < MOST_ATTEMPTS {
            db.put_back_ipod_play(device, &later)?;
        }
        return Ok(if missing {
            Sent::Missing
        } else {
            Sent::Failed(error.to_string())
        });
    }
    if !db.take_ipod_play(play.id)? {
        return Ok(Sent::Gone);
    }
    let request = ScrobbleRequest {
        song_id: play.item_id.clone(),
        submission: ScrobbleSubmission::Played,
        position_seconds: None,
        played_at_unix_seconds: u64::try_from(play.played_at).ok(),
    };
    let sent = tokio::time::timeout(ANSWER, provider.scrobble(request)).await;
    let Err(error) = sent.unwrap_or_else(|_| Err(silent())) else {
        return Ok(Sent::Counted);
    };
    if surely_not_counted(&error) {
        db.put_back_ipod_play(device, &later)?;
    }
    Ok(Sent::Failed(error.to_string()))
}

fn surely_not_counted(error: &ProviderError) -> bool {
    match error {
        // A gateway that waited in vain does not know either. Without a status, the answer was lost.
        ProviderError::Http { status, .. } => {
            status.is_some_and(|status| !matches!(status, 502 | 504 | 524))
        }
        ProviderError::Deserialization(_) | ProviderError::Other(_) => false,
        _ => true,
    }
}

#[cfg(test)]
#[path = "ipod_plays_tests.rs"]
mod tests;
