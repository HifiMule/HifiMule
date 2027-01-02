// Real ABS admission, preview, local files and manifest publication; only HTTP is simulated.
#[tokio::test]
async fn m4b_audiobookshelf_preview_and_managed_transfer() {
    use crate::providers::ProviderLibraryRole;
    let audio = include_bytes!("../../tests/fixtures/audiobookshelf/tags/chapters-faststart.m4a");
    let presets: Value =
        serde_json::from_slice(include_bytes!("../../assets/device-profiles.json")).unwrap();
    for role in [ProviderLibraryRole::Audiobook, ProviderLibraryRole::Podcast] {
        let book = role == ProviderLibraryRole::Audiobook;
        let mut server = mockito::Server::new_async().await;
        let _login = server
            .mock("POST", "/login")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"user":{"accessToken":"fixture-token"}}"#)
            .create_async()
            .await;
        let _libraries = server.mock("GET", "/api/libraries").with_status(200)
            .with_header("content-type", "application/json")
            .with_body(serde_json::json!({"libraries":[{"id":"l","name":"Spoken","mediaType":if book {"book"} else {"podcast"}}]}).to_string()).create_async().await;
        let provider = Arc::new(
            crate::providers::audiobookshelf::AudiobookshelfProvider::from_stored_config(
                &server.url(),
                "fixture",
                "fixture",
                "l",
                role,
            )
            .await
            .unwrap(),
        );
        let _play = server.mock("POST", if book {"/api/items/i/play"} else {"/api/items/i/play/e"})
            .match_body(mockito::Matcher::Json(serde_json::json!({"forceDirectPlay":true})))
            .with_status(200).with_header("content-type", "application/json")
            .with_body(serde_json::json!({"id":"session","serverVersion":"2.37.1","libraryId":"l","libraryItemId":"i",
                "mediaType":if book {"book"} else {"podcast"},"episodeId":"e","playMethod":0,
                "audioTracks":[{"ino":"f","contentUrl":"/api/items/i/file/f","mimeType":"audio/mp4","codec":"aac"}]
            }).to_string()).create_async().await;
        let _probe = server
            .mock("GET", "/api/items/i/file/f")
            .match_header("range", "bytes=0-0")
            .with_status(206)
            .with_header("content-type", "audio/mp4")
            .with_header("accept-ranges", "bytes")
            .with_header("content-range", &format!("bytes 0-0/{}", audio.len()))
            .with_body(vec![audio[0]])
            .create_async()
            .await;
        let _download = server
            .mock("GET", "/api/items/i/file/f")
            .match_header("range", mockito::Matcher::Missing)
            .with_status(200)
            .with_header("content-type", "audio/mp4")
            .with_body(audio)
            .create_async()
            .await;
        let _close = server
            .mock("POST", "/api/session/session/close")
            .with_status(200)
            .create_async()
            .await;
        let progress = server
            .mock(
                "PATCH",
                mockito::Matcher::Regex("/api/me/progress/.*".into()),
            )
            .expect(0)
            .create_async()
            .await;
        let id = if book {
            "abs-track-6c.69.6d.66"
        } else {
            "abs-episode-6c.69.6d.65"
        };
        let detail_body = |metadata: Value| {
            let file = serde_json::json!({"ino":"f","index":1,"duration":1,"bitRate":128000,"channels":2,"metadata":metadata});
            serde_json::json!({"id":"i","libraryId":"l","mediaType":if book {"book"} else {"podcast"},"media":
                if book {serde_json::json!({"id":"m","metadata":{"title":"Current book","authors":[{"name":"Author"}]},"audioFiles":[file]})}
                else {serde_json::json!({"id":"m","metadata":{"title":"Show"},"episodes":[{"id":"e","title":"Episode","audioFile":file}]})}
            }).to_string()
        };
        for (metadata, expected) in [
            (serde_json::json!({"ext":".m4b"}), "m4b"),
            (serde_json::json!({"ext":".M4B"}), "m4b"),
            (Value::Null, "m4a"),
            (serde_json::json!("broken"), "m4a"),
            (serde_json::json!({"ext":12}), "m4a"),
            (serde_json::json!({"filename":"not-evidence.m4b"}), "m4a"),
            (serde_json::json!({"ext":".m4a"}), "m4a"),
        ] {
            let detail = server
                .mock("GET", "/api/items/i")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(detail_body(metadata.clone()))
                .create_async()
                .await;
            let media = provider.resolve_sync_media(id).await.unwrap();
            assert_eq!(media.container, expected, "{role:?} metadata {metadata}");
            assert_eq!(media.codec, "aac");
            let playback = provider.resolve_playback(id).await.unwrap();
            assert_eq!(
                playback.representations[0].container.as_deref(),
                Some("m4a")
            );
            detail.remove_async().await;
        }
        let _detail = server
            .mock("GET", "/api/items/i")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(detail_body(serde_json::json!({"ext":".m4b"})))
            .create_async()
            .await;
        let mut add = add_item(id, None);
        add.media_role = if book {
            crate::device::MediaRole::Audiobook
        } else {
            crate::device::MediaRole::Podcast
        };
        add.name = "Part".into();
        add.album = Some("Spoken".into());
        add.artist = Some("Author".into());
        add.size_bytes = audio.len() as u64;
        add.duration_seconds = 1;
        let db = Arc::new(crate::db::Database::memory().unwrap());
        let other_server = db
            .upsert_server(
                "http://other.invalid",
                "subsonic",
                "fixture",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let source_server = db
            .upsert_audiobookshelf_server(
                &server.url(),
                "fixture",
                "l",
                if book {
                    crate::db::AudiobookshelfLibraryRole::Audiobook
                } else {
                    crate::db::AudiobookshelfLibraryRole::Podcast
                },
                None,
                None,
                None,
            )
            .unwrap();
        add.server_id = db.get_server(&source_server).unwrap().unwrap().server_id;
        let selected = db.get_server_config().unwrap().unwrap();
        assert_eq!(selected.id, other_server);
        for (profile_id, allowed, local_encoding) in [
            ("modern-dap-lossless-m4b", true, false),
            ("rockbox-audiobooks-m4b", true, false),
            ("audiobooks-m4b-mp3", true, false),
            ("pocketbook-audiobooks", true, false),
            ("android-voice-audiobooks", true, false),
            ("garmin-music", true, false),
            ("apple-ipod", true, false),
            ("passthrough", true, false),
            ("modern-dap-lossless", false, false),
            ("sony-walkman-aac-flac", false, false),
            ("spoken-word-mp3-96", false, false),
            ("spoken-word-mp3-96", false, true),
            ("generic-mp3-player", false, false),
            ("generic-mp3-player", false, true),
            ("modern-dap-lossless", false, true),
        ] {
            let lossless = profile_id == "modern-dap-lossless";
            use ffmpeg_next::codec::Id;
            let (converted_extension, converted_codec, max_rate) = match profile_id {
                "modern-dap-lossless" => ("flac", Id::FLAC, 192_000),
                "sony-walkman-aac-flac" => ("mp4", Id::AAC, 48_000),
                _ => ("mp3", Id::MP3, 44_100),
            };
            add.max_bitrate_override_kbps = (local_encoding && !lossless).then_some(512);
            let profile = presets["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == profile_id)
                .unwrap()["deviceProfile"]
                .clone();
            let profile = (!profile.is_null()).then_some(profile);
            use crate::db::TranscodingLocation::{Local, Server};
            // The selected server has the opposite setting from the book's source.
            db.update_server_settings(
                &other_server,
                None,
                None,
                Some(if local_encoding { Server } else { Local }),
            )
            .unwrap();
            db.update_server_settings(
                &source_server,
                None,
                None,
                Some(if local_encoding { Local } else { Server }),
            )
            .unwrap();
            let local_encoding_servers =
                sync_local_encoding_servers(&db, selected.server_id.as_deref()).unwrap();
            let mut delta = crate::sync::SyncDelta {
                adds: vec![add.clone()],
                provenance_updates: Default::default(),
                blocked: vec![],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };
            preflight_provider_media_adds(
                &mut delta,
                provider.clone(),
                profile.as_ref(),
                None,
                &local_encoding_servers,
            )
            .await;
            assert_eq!(
                delta.blocked.is_empty(),
                allowed || local_encoding || profile.is_some(),
                "preview {role:?}/{profile_id}: {:?}",
                delta.blocked
            );
            assert_eq!(delta.adds.len(), usize::from(allowed || local_encoding || profile.is_some()));
            if let Some(add) = delta.adds.first() {
                let expected = if allowed {
                    "verified-direct-format"
                } else {
                    crate::sync::LOCAL_MEDIA_ENCODING_REASON
                };
                assert_eq!(add.reason_code.as_deref(), Some(expected));
            }
            crate::sync::estimate_delta_outputs(&mut delta, profile.as_ref(), None);
            if local_encoding && profile_id == "generic-mp3-player" {
                assert!(delta.adds[0].size_bytes >= 32_000);
            }
            let root = tempfile::tempdir().unwrap();
            let manifest = crate::device::DeviceManifest {
                device_id: "m4b-device".into(),
                managed_paths: vec!["Music".into()],
                audiobook_path: Some("Audiobooks".into()),
                podcast_path: Some("Podcasts".into()),
                ..Default::default()
            };
            let io: Arc<dyn crate::device_io::DeviceIO> =
                Arc::new(crate::device_io::MscBackend::new(root.path().to_path_buf()));
            crate::device::write_manifest(io.clone(), &manifest)
                .await
                .unwrap();
            let devices = Arc::new(crate::device::DeviceManager::new(db.clone()));
            devices
                .handle_device_detected(root.path().to_path_buf(), manifest, io.clone())
                .await
                .unwrap();

            let fail_first_attempt = book && local_encoding && profile_id != "generic-mp3-player";
            let mut attempt = 0;
            let written = loop {
                let inject_failure = fail_first_attempt && attempt == 0;
                let connection_io = match (inject_failure, lossless) {
                    (true, true) => {
                        crate::sync::tests::report_truncated_audio_write_success(io.clone())
                    }
                    (true, false) => crate::sync::tests::fail_audio_writes_after(io.clone(), 1),
                    (false, _) => io.clone(),
                };
                devices.set_test_sync_io(root.path(), connection_io).await;
                let target: crate::sync::SyncTarget =
                    devices.get_selected_sync_target().await.unwrap().into();
                let operations = Arc::new(crate::sync::SyncOperationManager::new());
                operations.create_operation("m4b-copy".into(), 1).await;
                let plan = crate::sync_plan::SyncPlan::from_delta(delta.clone(), &target.manifest)
                    .unwrap();
                let mut settings = crate::sync_performance::SyncPerformance::default();
                if book && local_encoding && profile_id == "generic-mp3-player" {
                    // Smaller than the tagged original and encoder headroom together.
                    settings.staging_max_bytes = 32 * 1024 * 1024;
                }
                let (_, errors) = crate::sync::execute_plan_sync_with_settings(
                    &plan,
                    &target,
                    crate::sync::ProviderSyncSource {
                        provider: provider.clone(),
                        transcoding_profile: profile.clone(),
                        providers_by_server: Default::default(),
                        local_encoding_servers: local_encoding_servers.clone(),
                    },
                    operations,
                    "m4b-copy".into(),
                    devices.clone(),
                    None,
                    settings,
                )
                .await
                .unwrap();
                let written = devices.get_current_device().await.unwrap().synced_items;
                if inject_failure {
                    assert_eq!(errors.len(), 1, "{errors:?}");
                    if lossless {
                        assert!(
                            errors[0]
                                .error_message
                                .contains("incomplete after transfer")
                        );
                    }
                    assert!(written.is_empty());
                    let durable: crate::device::DeviceManifest =
                        crate::device::manifest_codec::decode_test_manifest(
                            &std::fs::read(root.path().join(".hifimule.json.zst")).unwrap(),
                        )
                        .unwrap();
                    assert!(durable.synced_items.is_empty());
                    assert_eq!(durable.audiobook_exports.pending.len(), 2);
                    assert_eq!(
                        durable
                            .audiobook_exports
                            .pending
                            .keys()
                            .filter(|p| root.path().join(p).exists())
                            .count(),
                        1
                    );
                    assert!(durable.audiobook_exports.playlists.is_empty());
                    attempt += 1;
                    continue;
                }
                assert!(errors.is_empty(), "{errors:?}");
                break written;
            };
            assert_eq!(
                written.len(),
                usize::from(allowed || local_encoding || profile.is_some()),
                "transfer {role:?}/{profile_id}"
            );
            if allowed || local_encoding || profile.is_some() {
                let item = &written[0];
                let will_convert = !allowed;
                assert!(
                    item.local_path.ends_with(&format!(
                        ".{}",
                        if will_convert {
                            converted_extension
                        } else {
                            "m4b"
                        }
                    )),
                    "{}",
                    item.local_path
                );
                assert!(item.local_path.starts_with(if book {
                    "Audiobooks/"
                } else {
                    "Podcasts/"
                }));
                let path = root.path().join(&item.local_path);
                let current = devices.get_current_device().await.unwrap();
                if will_convert {
                    let members = current.audiobook_exports.parts.get(&item.local_path);
                    if book {
                        let members = members.expect("Chapter exports recorded in order");
                        assert_eq!(members.len(), 2, "{role:?}/{profile_id}");
                        assert_eq!(members[0].path, item.local_path);
                        let playlist = path.parent().unwrap().join("Spoken.m3u");
                        let body = std::fs::read_to_string(playlist).unwrap();
                        assert_eq!(
                            body.lines().skip(1).collect::<Vec<_>>(),
                            members
                                .iter()
                                .map(|m| m.path.rsplit('/').next().unwrap())
                                .collect::<Vec<_>>()
                        );
                        assert_eq!(
                            item.size_bytes,
                            members.iter().map(|m| m.size_bytes).sum::<u64>()
                        );
                    } else {
                        assert!(members.is_none());
                    }
                    let mut decoded_micros = 0;
                    for part in members
                        .into_iter()
                        .flatten()
                        .map(|m| root.path().join(&m.path))
                        .chain(members.is_none().then_some(path.clone()))
                    {
                        let source =
                            hifimule_daemon::source_audio::SourceDecoder::open(&part).unwrap();
                        let decoder = source.decoder();
                        assert_eq!(decoder.id(), converted_codec, "{role:?}/{profile_id}");
                        if converted_codec == Id::MP3 {
                            let ceiling = if profile_id == "generic-mp3-player" {
                                268800
                            } else {
                                100800
                            };
                            assert!(decoder.bit_rate() <= ceiling);
                        }
                        assert!(decoder.channels() <= 2);
                        assert!(decoder.rate() <= max_rate);
                        decoded_micros += source
                            .decode(|| Ok(()), |_| Ok(()))
                            .unwrap()
                            .decoded_duration_micros;
                    }
                    if book {
                        let original = root.path().join("original.m4b");
                        std::fs::write(&original, audio).unwrap();
                        let decoded = hifimule_daemon::source_audio::SourceDecoder::open(&original)
                            .unwrap()
                            .decode(|| Ok(()), |_| Ok(()))
                            .unwrap()
                            .decoded_duration_micros;
                        let tolerance = if lossless { 1 } else { 50000 };
                        assert!(
                            decoded.abs_diff(decoded_micros) <= tolerance,
                            "{profile_id}: original {decoded}µs vs chapters {decoded_micros}µs"
                        );
                    }
                } else if book {
                    let source = root.path().join("source.m4b");
                    std::fs::write(&source, audio).unwrap();
                    let before = mp4ameta::Tag::read_from_path(&source).unwrap();
                    let after = mp4ameta::Tag::read_from_path(&path).unwrap();
                    assert_eq!(after.album(), Some("Current book"));
                    assert_eq!(before.chapter_list(), after.chapter_list());
                    assert_eq!(before.chapter_track(), after.chapter_track());
                    let packets = |path: &std::path::Path| {
                        let mut context = ffmpeg_next::format::input(path).unwrap();
                        let index = context
                            .streams()
                            .best(ffmpeg_next::media::Type::Audio)
                            .unwrap()
                            .index();
                        context
                            .packets()
                            .filter(|(s, _)| s.index() == index)
                            .map(|(_, p)| p.data().unwrap().to_vec())
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(packets(&source), packets(&path));
                } else {
                    assert_eq!(std::fs::read(&path).unwrap(), audio);
                }
                if !book || !will_convert {
                    assert_eq!(item.size_bytes, std::fs::metadata(&path).unwrap().len());
                    assert!(current.audiobook_exports.playlists.is_empty());
                }
            }
            assert_eq!(
                devices.get_current_device().await.unwrap().synced_items,
                written
            );
            let durable: crate::device::DeviceManifest =
                crate::device::manifest_codec::decode_test_manifest(
                    &std::fs::read(root.path().join(".hifimule.json.zst")).unwrap(),
                )
                .unwrap();
            assert_eq!(durable.synced_items, written);
            assert_eq!(
                durable.audiobook_exports,
                devices
                    .get_current_device()
                    .await
                    .unwrap()
                    .audiobook_exports
            );
        }
        _play.remove_async().await;
        _probe.remove_async().await;
        for (mime, codec, expected) in [
            ("audio/mpeg", "mp3", Some("mp3")),
            ("audio/mp4", "alac", None),
        ] {
            let play = server.mock("POST", if book {"/api/items/i/play"} else {"/api/items/i/play/e"})
                .with_status(200).with_header("content-type", "application/json")
                .with_body(serde_json::json!({"id":"session","serverVersion":"2.37.1","libraryId":"l","libraryItemId":"i",
                    "mediaType":if book {"book"} else {"podcast"},"episodeId":"e","playMethod":0,
                    "audioTracks":[{"ino":"f","contentUrl":"/api/items/i/file/f","mimeType":mime,"codec":codec}]
                }).to_string()).create_async().await;
            let probe = server
                .mock("GET", "/api/items/i/file/f")
                .match_header("range", "bytes=0-0")
                .with_status(206)
                .with_header("content-type", mime)
                .with_header("accept-ranges", "bytes")
                .with_header("content-range", "bytes 0-0/100")
                .with_body("x")
                .create_async()
                .await;
            let media = provider.resolve_sync_media(id).await;
            if let Some(container) = expected {
                assert_eq!(
                    media.unwrap().container,
                    container,
                    "a misleading M4B extension must not relabel MP3"
                );
            } else {
                assert!(media.is_err(), "M4B extension must not admit ALAC");
            }
            play.remove_async().await;
            probe.remove_async().await;
        }
        progress.assert_async().await;
    }
}
