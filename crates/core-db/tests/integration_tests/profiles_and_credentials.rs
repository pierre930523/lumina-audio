use core_db::credential::{CredentialStore, FallbackCredentialStore, MemoryCredentialStore};
use core_db::error::{DbError, ProfileError};
use core_db::open_test_database;
use core_db::repository::library::{Artist, LibraryRepository, PairedClient};
use core_db::repository::profile::ProfileRepository;
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, Profile, ProviderKind, TrackSource};
use std::sync::Arc;

#[tokio::test]
async fn test_profile_protection_invariants() {
    let pool = open_test_database().await.unwrap();

    // 1. First profile created automatically becomes default even if passed is_default: false
    let p1 = ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "p1".into(),
            name: "Alice".into(),
            avatar_color: "#FF0000".into(),
            is_default: false,
        },
    )
    .await
    .unwrap();
    assert!(p1.is_default);

    // 2. Second profile created as non-default
    let p2 = ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "p2".into(),
            name: "Bob".into(),
            avatar_color: "#00FF00".into(),
            is_default: false,
        },
    )
    .await
    .unwrap();
    assert!(!p2.is_default);

    // 3. Attempting to unset is_default on p1 fails with CannotUnsetDefaultProfile
    let p1_unset = Profile {
        id: "p1".into(),
        name: "Alice Updated".into(),
        avatar_color: "#FF0000".into(),
        is_default: false,
    };
    match ProfileRepository::update_profile(&pool, &p1_unset).await {
        Err(DbError::Profile(ProfileError::CannotUnsetDefaultProfile)) => {}
        other => panic!("expected CannotUnsetDefaultProfile, got {:?}", other),
    }

    // 4. Attempting to delete default profile p1 fails
    match ProfileRepository::delete_profile(&pool, "p1").await {
        Err(DbError::Profile(ProfileError::CannotDeleteDefault(id))) => assert_eq!(id, "p1"),
        other => panic!("expected CannotDeleteDefault, got {:?}", other),
    }

    // 5. Switching default to p2 atomically unsets p1
    let p2_make_default = Profile {
        id: "p2".into(),
        name: "Bob Default".into(),
        avatar_color: "#00FF00".into(),
        is_default: true,
    };
    ProfileRepository::update_profile(&pool, &p2_make_default)
        .await
        .unwrap();

    let p1_refreshed = ProfileRepository::get_profile(&pool, "p1")
        .await
        .unwrap()
        .unwrap();
    assert!(!p1_refreshed.is_default);

    let p2_refreshed = ProfileRepository::get_profile(&pool, "p2")
        .await
        .unwrap()
        .unwrap();
    assert!(p2_refreshed.is_default);

    // 6. Now p1 is not default, deleting p1 succeeds
    ProfileRepository::delete_profile(&pool, "p1")
        .await
        .unwrap();
    assert!(
        ProfileRepository::get_profile(&pool, "p1")
            .await
            .unwrap()
            .is_none()
    );

    // 7. Deleting p2 (now the last remaining profile) fails with CannotDeleteLastProfile
    match ProfileRepository::delete_profile(&pool, "p2").await {
        Err(DbError::Profile(ProfileError::CannotDeleteLastProfile)) => {}
        other => panic!("expected CannotDeleteLastProfile, got {:?}", other),
    }
}

#[tokio::test]
async fn test_profile_favorites_and_play_history() {
    let pool = open_test_database().await.unwrap();

    let p = ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "user_prof".into(),
            name: "Listener".into(),
            avatar_color: "#123456".into(),
            is_default: true,
        },
    )
    .await
    .unwrap();

    // Favorites
    assert!(
        !LibraryRepository::is_favorite(&pool, &p.id, "album", "alb-123")
            .await
            .unwrap()
    );
    LibraryRepository::add_favorite(&pool, &p.id, "album", "alb-123")
        .await
        .unwrap();
    assert!(
        LibraryRepository::is_favorite(&pool, &p.id, "album", "alb-123")
            .await
            .unwrap()
    );

    let favs = LibraryRepository::list_favorites_for_profile(&pool, &p.id, Some("album"))
        .await
        .unwrap();
    assert_eq!(favs.len(), 1);
    assert_eq!(favs[0].item_id, "alb-123");

    let removed = LibraryRepository::remove_favorite(&pool, &p.id, "album", "alb-123")
        .await
        .unwrap();
    assert!(removed);
    assert!(
        !LibraryRepository::is_favorite(&pool, &p.id, "album", "alb-123")
            .await
            .unwrap()
    );

    // Play History
    // First set up artist, album, version, track for relational foreign key
    let artist = Artist {
        id: "art-hist".into(),
        name: "Historical Artist".into(),
        sort_name: "Historical Artist".into(),
        musicbrainz_id: None,
        biography: None,
        image_path: None,
        preference: 0,
    };
    LibraryRepository::insert_artist(&pool, &artist)
        .await
        .unwrap();

    let album = CanonicalAlbum::new("Historical Album", "Historical Artist").unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, Some("art-hist"))
        .await
        .unwrap();

    let version = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "loc-v1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &version)
        .await
        .unwrap();

    let track = TrackSource::new(
        &version.id,
        ProviderKind::Local,
        "loc-t1",
        "Track 1",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &track)
        .await
        .unwrap();

    LibraryRepository::record_play(&pool, &p.id, &track.id, 180_000)
        .await
        .unwrap();
    LibraryRepository::record_play(&pool, &p.id, &track.id, 200_000)
        .await
        .unwrap();

    let history = LibraryRepository::get_recent_history(&pool, &p.id, 10)
        .await
        .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].track_source_id, track.id);
}

#[tokio::test]
async fn test_credential_isolation_and_fallback() {
    let memory_store = MemoryCredentialStore::new();

    // Test URL-safe and high-entropy 256-bit binary tokens
    let high_entropy_secret = "4f8a9b2c1d3e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a";
    memory_store
        .set_secret("com.lumina.audio", "qobuz_auth_token", high_entropy_secret)
        .await
        .unwrap();

    let fetched = memory_store
        .get_secret("com.lumina.audio", "qobuz_auth_token")
        .await
        .unwrap();
    assert_eq!(fetched.as_deref(), Some(high_entropy_secret));

    // Fallback store test
    let fallback_store = FallbackCredentialStore::new(Arc::new(memory_store.clone()));
    let fallback_fetched = fallback_store
        .get_secret("com.lumina.audio", "qobuz_auth_token")
        .await
        .unwrap();
    assert_eq!(fallback_fetched.as_deref(), Some(high_entropy_secret));

    // Secret Isolation verification: ensure no sensitive keys exist in SQLite schema
    let pool = open_test_database().await.unwrap();
    let schemas: Vec<(String,)> =
        sqlx::query_as("SELECT sql FROM sqlite_master WHERE type = 'table' AND sql IS NOT NULL")
            .fetch_all(&pool)
            .await
            .unwrap();

    let forbidden_keys = [
        "user_auth_token",
        "oauth_access_token",
        "deezer_arl",
        "smb_password",
        "password_hash",
        "client_secret",
        "refresh_token",
    ];

    for (schema_sql,) in schemas {
        for forbidden in &forbidden_keys {
            assert!(
                !schema_sql.to_lowercase().contains(forbidden),
                "Secret isolation violated: found '{}' in schema:\n{}",
                forbidden,
                schema_sql
            );
        }
    }
}

#[cfg(feature = "os-keyring")]
#[tokio::test]
async fn test_keyring_store_direct_and_persistence() {
    use core_db::credential::{CredentialError, KeyringStore};

    let service = "com.lumina.audio.test";
    let key = format!("test_key_{}", uuid::Uuid::new_v4());
    let secret = "secret_auth_token_wal_verified_9999";

    let keyring = KeyringStore::new();

    // Verify set_secret and cross-thread persistence with spawn_blocking
    match keyring.set_secret(service, &key, secret).await {
        Ok(()) => {
            // Retrieve secret from another task / thread
            let get_handle = tokio::spawn({
                let keyring = keyring.clone();
                let key = key.clone();
                async move { keyring.get_secret(service, &key).await }
            });
            let retrieved = get_handle
                .await
                .unwrap()
                .expect("get_secret should succeed");
            assert_eq!(retrieved.as_deref(), Some(secret));

            // Test deletion
            keyring
                .delete_secret(service, &key)
                .await
                .expect("delete_secret should succeed");
            let after_delete = keyring
                .get_secret(service, &key)
                .await
                .expect("get_secret after delete should succeed");
            assert_eq!(after_delete, None);

            // Test FallbackCredentialStore wrapping functional KeyringStore
            let fallback = FallbackCredentialStore::new(Arc::new(keyring.clone()));
            let fb_key = format!("test_fb_key_{}", uuid::Uuid::new_v4());
            let fb_secret = "fallback_wrapped_secret_token";
            fallback
                .set_secret(service, &fb_key, fb_secret)
                .await
                .unwrap();
            let fb_fetched = fallback.get_secret(service, &fb_key).await.unwrap();
            assert_eq!(fb_fetched.as_deref(), Some(fb_secret));
            fallback.delete_secret(service, &fb_key).await.unwrap();
            assert_eq!(fallback.get_secret(service, &fb_key).await.unwrap(), None);
        }
        Err(CredentialError::System(err)) | Err(CredentialError::Unavailable(err)) => {
            // Graceful degradation when running in headless / container environments without an OS keyring daemon (e.g. headless Linux CI)
            eprintln!("Keyring daemon unavailable in this environment: {err}");
            let fallback_store = FallbackCredentialStore::new(Arc::new(keyring));
            fallback_store
                .set_secret(service, &key, secret)
                .await
                .unwrap();
            let retrieved = fallback_store.get_secret(service, &key).await.unwrap();
            assert_eq!(retrieved.as_deref(), Some(secret));
            fallback_store.delete_secret(service, &key).await.unwrap();
            let after_delete = fallback_store.get_secret(service, &key).await.unwrap();
            assert_eq!(after_delete, None);
        }
        Err(other) => panic!("Unexpected error from KeyringStore: {:?}", other),
    }
}

#[tokio::test]
async fn test_paired_clients_persistence_and_token_hashes() {
    let pool = open_test_database().await.unwrap();

    let c1 = PairedClient {
        id: "client-1".into(),
        device_name: "iPhone 16 Pro".into(),
        platform: "ios".into(),
        token_hash: "hash_alpha_111".into(),
        created_at: "2026-11-17T10:00:00Z".into(),
        last_seen_at: "2026-11-17T10:00:00Z".into(),
    };
    let c2 = PairedClient {
        id: "client-2".into(),
        device_name: "Pixel 9".into(),
        platform: "android".into(),
        token_hash: "hash_beta_222".into(),
        created_at: "2026-11-17T11:00:00Z".into(),
        last_seen_at: "2026-11-17T11:00:00Z".into(),
    };

    LibraryRepository::insert_paired_client(&pool, &c1)
        .await
        .unwrap();
    LibraryRepository::insert_paired_client(&pool, &c2)
        .await
        .unwrap();

    let hashes = LibraryRepository::list_paired_token_hashes(&pool)
        .await
        .unwrap();
    assert_eq!(hashes.len(), 2);
    assert!(hashes.contains(&"hash_alpha_111".to_string()));
    assert!(hashes.contains(&"hash_beta_222".to_string()));

    LibraryRepository::touch_paired_client_by_hash(&pool, "hash_alpha_111")
        .await
        .unwrap();
    let clients = LibraryRepository::list_paired_clients(&pool).await.unwrap();
    assert_eq!(clients.len(), 2);

    assert!(
        LibraryRepository::delete_paired_client(&pool, "client-1")
            .await
            .unwrap()
    );
    assert!(
        !LibraryRepository::delete_paired_client(&pool, "client-1")
            .await
            .unwrap()
    );
    assert_eq!(
        LibraryRepository::list_paired_token_hashes(&pool)
            .await
            .unwrap()
            .len(),
        1
    );
}
