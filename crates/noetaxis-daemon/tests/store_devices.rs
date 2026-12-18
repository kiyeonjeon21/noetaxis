//! Enrolled devices and enrollment tokens through the store: a token
//! enrolls exactly one device, also when two enrollments race for it; a
//! used, an expired, an unknown, a malformed and a wrong token are each
//! refused with their own error and create no device, also while another
//! connection holds the write transaction; a refused or failed
//! enrollment writes nothing; a device credential verifies, a wrong secret
//! and an unknown ID are refused alike, and a revoked device is told apart
//! only with its right secret; a revoke keeps its first time and an unknown
//! device is refused; the terminal input grant is granted once, revoked,
//! refused for an unknown device and held by no revoked device; the table's
//! constraints on digests and revocations; and the database and its WAL
//! hold no raw token or secret.
//!
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.
//! No fixed sleep gates an assertion: the three sleeps are deliberate
//! wall-clock delays, one past a token's lifetime, one between two revokes
//! and one between two grants, each documented where it is.

mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_daemon::device_auth::{self, TOKEN_ID_SEPARATOR};
use noetaxis_daemon::id::{DeviceId, EnrollmentTokenId};
use noetaxis_daemon::store::{
    DATABASE_FILE, Device, DeviceVerdict, EnrolledDevice, Store, StoreError,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension};

use scratch_support::Scratch;

/// A fresh state directory for one test, under the target tmp dir, that no
/// other test or run uses; it does not exist yet.
fn scratch(test: &str) -> Scratch {
    scratch_support::scratch("noetaxis-daemon-store-devices", test)
}

/// A lifetime no test outlives.
const HOUR: Duration = Duration::from_secs(3600);

/// A plain read-write connection to the store database of `dir`.
fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join(DATABASE_FILE)).unwrap()
}

/// The `used_at` and `device_id` of the enrollment token `id`.
fn token_use(dir: &Path, id: &EnrollmentTokenId) -> (Option<i64>, Option<String>) {
    raw(dir)
        .query_row(
            "SELECT used_at, device_id FROM enrollment_tokens WHERE id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// The number of rows of `table` in the store of `dir`.
fn count(dir: &Path, table: &str) -> i64 {
    raw(dir)
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// Whether `haystack` contains `needle`, without printing either.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn side_file(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

fn enroll(store: &Store, name: &str) -> EnrolledDevice {
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    store.enroll_device(issued.token.as_str(), name).unwrap()
}

#[test]
fn an_issued_token_enrolls_one_device_whose_secret_verifies() {
    let dir = scratch("enroll");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    assert!(issued.id.as_str().starts_with("enr_"));
    assert!(
        issued
            .token
            .as_str()
            .starts_with(&format!("{}{TOKEN_ID_SEPARATOR}", issued.id))
    );
    assert_eq!(
        issued.expires_at - issued.created_at,
        i64::try_from(HOUR.as_millis()).unwrap()
    );
    assert_eq!(token_use(&dir, &issued.id), (None, None));

    let enrolled = store
        .enroll_device(issued.token.as_str(), "studio laptop")
        .unwrap();
    let device = &enrolled.device;
    assert!(device.id.as_str().starts_with("dev_"));
    assert_eq!(device.name, "studio laptop");
    assert!(device.enrolled_at >= issued.created_at);
    assert_eq!(device.revoked_at, None);
    assert_eq!(enrolled.secret.as_str().len(), 64);
    assert_eq!(
        token_use(&dir, &issued.id),
        (Some(device.enrolled_at), Some(device.id.to_string()))
    );

    assert_eq!(store.devices().unwrap(), std::slice::from_ref(device));
    assert_eq!(
        store
            .verify_device(device.id.as_str(), enrolled.secret.as_str())
            .unwrap(),
        DeviceVerdict::Accepted(device.clone())
    );
    assert!(store.revoked_device_ids().unwrap().is_empty());

    // Another store on the same directory, as an administrative command
    // beside the daemon, sees the device.
    let other = Store::open(&dir).unwrap();
    assert_eq!(other.devices().unwrap(), std::slice::from_ref(device));
}

#[test]
fn a_second_enrollment_with_one_token_is_refused_as_used_and_creates_no_device() {
    let dir = scratch("used");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    let first = store.enroll_device(issued.token.as_str(), "first").unwrap();
    let minted = count(&dir, "minted_ids");

    let error = store
        .enroll_device(issued.token.as_str(), "second")
        .unwrap_err();
    match &error {
        StoreError::EnrollmentTokenUsed { id } => assert_eq!(id, &issued.id),
        other => panic!("expected EnrollmentTokenUsed, got {other:?}"),
    }
    assert!(
        !error.to_string().contains(issued.token.as_str()),
        "{error}"
    );
    assert_eq!(
        store.devices().unwrap(),
        std::slice::from_ref(&first.device)
    );
    assert_eq!(count(&dir, "minted_ids"), minted);
    assert_eq!(
        token_use(&dir, &issued.id),
        (
            Some(first.device.enrolled_at),
            Some(first.device.id.to_string())
        )
    );
}

#[test]
fn an_expired_token_is_refused_and_creates_no_device() {
    let dir = scratch("expired");
    let store = Store::open(&dir).unwrap();

    // A token issued with a zero lifetime is already expired.
    let zero = store.issue_enrollment_token(Duration::ZERO).unwrap();
    assert_eq!(zero.expires_at, zero.created_at);
    // A short lifetime runs out.
    let short = store
        .issue_enrollment_token(Duration::from_millis(50))
        .unwrap();
    assert_eq!(short.expires_at, short.created_at + 50);
    // A deliberate wall-clock wait past the short token's 50 ms lifetime,
    // which only the clock ends; it waits for no state of the store, and a
    // sleep never ends early, so a loaded machine only makes it longer.
    thread::sleep(Duration::from_millis(120));

    for issued in [&zero, &short] {
        let error = store
            .enroll_device(issued.token.as_str(), "late")
            .unwrap_err();
        match &error {
            StoreError::EnrollmentTokenExpired { id, expires_at } => {
                assert_eq!(id, &issued.id);
                assert_eq!(*expires_at, issued.expires_at);
            }
            other => panic!("expected EnrollmentTokenExpired, got {other:?}"),
        }
        assert!(
            !error.to_string().contains(issued.token.as_str()),
            "{error}"
        );
        assert_eq!(token_use(&dir, &issued.id), (None, None));
    }
    assert!(store.devices().unwrap().is_empty());
    assert_eq!(count(&dir, "devices"), 0);

    // A token still within its lifetime enrolls.
    let fresh = store.issue_enrollment_token(HOUR).unwrap();
    store
        .enroll_device(fresh.token.as_str(), "on time")
        .unwrap();
    assert_eq!(store.devices().unwrap().len(), 1);
}

#[test]
fn an_unknown_malformed_or_wrong_token_is_refused_as_invalid() {
    let dir = scratch("invalid");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    let (id, random) = issued
        .token
        .as_str()
        .split_once(TOKEN_ID_SEPARATOR)
        .unwrap();
    let mut wrong = random.to_owned().into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).unwrap();
    let unknown = EnrollmentTokenId::mint().unwrap();
    let minted = count(&dir, "minted_ids");

    for presented in [
        String::new(),
        "garbage".to_owned(),
        id.to_owned(),
        format!("{id}{TOKEN_ID_SEPARATOR}"),
        format!("{id}{TOKEN_ID_SEPARATOR}{wrong}"),
        format!("{id}{TOKEN_ID_SEPARATOR}{random}0"),
        format!("{unknown}{TOKEN_ID_SEPARATOR}{random}"),
        random.to_owned(),
        issued.token.as_str().to_uppercase(),
    ] {
        let error = store.enroll_device(&presented, "intruder").unwrap_err();
        assert!(
            matches!(error, StoreError::EnrollmentTokenInvalid),
            "{error:?}"
        );
        assert!(
            presented.is_empty() || !error.to_string().contains(&presented),
            "{error}"
        );
    }
    assert!(store.devices().unwrap().is_empty());
    assert_eq!(count(&dir, "minted_ids"), minted);
    assert_eq!(token_use(&dir, &issued.id), (None, None));

    // The right token still enrolls after the refusals.
    store.enroll_device(issued.token.as_str(), "owner").unwrap();
}

#[test]
fn a_blank_device_name_is_refused_without_using_the_token() {
    let dir = scratch("blank-name");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    for name in ["", "  ", "\t\n"] {
        assert!(matches!(
            store.enroll_device(issued.token.as_str(), name),
            Err(StoreError::EmptyDeviceName)
        ));
    }
    assert_eq!(token_use(&dir, &issued.id), (None, None));
    store.enroll_device(issued.token.as_str(), "named").unwrap();
}

#[test]
fn an_enrollment_failed_at_its_last_moment_leaves_no_device_and_an_unused_token() {
    let dir = scratch("rolled-back");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    let minted = count(&dir, "minted_ids");
    store
        .set_before_commit(Some(Box::new(|_| Err("failed on purpose".to_owned()))))
        .unwrap();
    assert!(matches!(
        store.enroll_device(issued.token.as_str(), "doomed"),
        Err(StoreError::RolledBack { .. })
    ));
    store.set_before_commit(None).unwrap();
    assert!(store.devices().unwrap().is_empty());
    assert_eq!(count(&dir, "minted_ids"), minted);
    assert_eq!(token_use(&dir, &issued.id), (None, None));
    // The token is still good for one enrollment.
    store.enroll_device(issued.token.as_str(), "kept").unwrap();
}

#[test]
fn two_concurrent_enrollments_with_one_token_enroll_exactly_one_device() {
    let dir = scratch("race");
    // Two stores, so the two enrollments race through SQLite's write lock as
    // two processes would, not through one store's writer lock.
    let stores = [Store::open(&dir).unwrap(), Store::open(&dir).unwrap()];
    const ROUNDS: usize = 16;
    for round in 0..ROUNDS {
        let issued = stores[0].issue_enrollment_token(HOUR).unwrap();
        let barrier = Barrier::new(stores.len());
        let outcomes: Vec<Result<EnrolledDevice, StoreError>> = thread::scope(|scope| {
            let handles: Vec<_> = stores
                .iter()
                .enumerate()
                .map(|(index, store)| {
                    let barrier = &barrier;
                    let token = issued.token.as_str();
                    scope.spawn(move || {
                        barrier.wait();
                        store.enroll_device(token, &format!("racer {index}"))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        let enrolled: Vec<&EnrolledDevice> = outcomes
            .iter()
            .filter_map(|outcome| outcome.as_ref().ok())
            .collect();
        assert_eq!(enrolled.len(), 1, "round {round}: {outcomes:?}");
        for outcome in &outcomes {
            if let Err(error) = outcome {
                assert!(
                    matches!(error, StoreError::EnrollmentTokenUsed { id } if id == &issued.id),
                    "round {round}: {error:?}"
                );
            }
        }
        assert_eq!(
            token_use(&dir, &issued.id).1,
            Some(enrolled[0].device.id.to_string())
        );
    }
    assert_eq!(stores[0].devices().unwrap().len(), ROUNDS);
}

#[test]
fn refused_enrollments_are_answered_while_another_connection_holds_the_write_transaction() {
    let dir = scratch("refused-without-write-lock");
    let store = Store::open(&dir).unwrap();
    let busy_timeout =
        Duration::from_millis(u64::try_from(store.busy_timeout_millis().unwrap()).unwrap());

    // The tokens are prepared before the write transaction is taken: a wrong
    // one, one with an unknown ID, a used one and an already expired one.
    let valid = store.issue_enrollment_token(HOUR).unwrap();
    let (id, random) = valid.token.as_str().split_once(TOKEN_ID_SEPARATOR).unwrap();
    let mut wrong = random.to_owned().into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    let wrong = format!(
        "{id}{TOKEN_ID_SEPARATOR}{}",
        String::from_utf8(wrong).unwrap()
    );
    let unknown = format!(
        "{}{TOKEN_ID_SEPARATOR}{random}",
        EnrollmentTokenId::mint().unwrap()
    );
    let used = store.issue_enrollment_token(HOUR).unwrap();
    let first = store.enroll_device(used.token.as_str(), "first").unwrap();
    // A token issued with a zero lifetime is already expired.
    let expired = store.issue_enrollment_token(Duration::ZERO).unwrap();
    let minted = count(&dir, "minted_ids");

    // Another connection holds the store's write transaction, as another
    // process writing to the same state directory would.
    let holder = Connection::open(store.database_path()).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();

    // Each refusal comes before the busy timeout, so it did not wait for the
    // write lock: a wait for it ends only when the timeout passes, with a
    // busy error. The bound is the whole timeout rather than a fraction of
    // it, so a loaded machine that slows the read does not fail the test.
    let refuse = |label: &str, presented: &str| -> StoreError {
        let started = Instant::now();
        let error = store.enroll_device(presented, "intruder").unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            elapsed < busy_timeout,
            "{label}: refused after {elapsed:?}, busy timeout {busy_timeout:?}"
        );
        error
    };
    for (label, presented) in [("wrong", &wrong), ("unknown", &unknown)] {
        let error = refuse(label, presented);
        assert!(
            matches!(error, StoreError::EnrollmentTokenInvalid),
            "{label}: {error:?}"
        );
    }
    match refuse("used", used.token.as_str()) {
        StoreError::EnrollmentTokenUsed { id } => assert_eq!(id, used.id),
        other => panic!("expected EnrollmentTokenUsed, got {other:?}"),
    }
    match refuse("expired", expired.token.as_str()) {
        StoreError::EnrollmentTokenExpired { id, expires_at } => {
            assert_eq!(id, expired.id);
            assert_eq!(expires_at, expired.expires_at);
        }
        other => panic!("expected EnrollmentTokenExpired, got {other:?}"),
    }

    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);

    // The refusals wrote nothing, and the valid token still enrolls.
    assert_eq!(
        store.devices().unwrap(),
        std::slice::from_ref(&first.device)
    );
    assert_eq!(count(&dir, "minted_ids"), minted);
    assert_eq!(token_use(&dir, &valid.id), (None, None));
    assert_eq!(token_use(&dir, &expired.id), (None, None));
    let enrolled = store.enroll_device(valid.token.as_str(), "owner").unwrap();
    assert_eq!(store.devices().unwrap().len(), 2);
    assert_eq!(
        token_use(&dir, &valid.id).1,
        Some(enrolled.device.id.to_string())
    );
}

#[test]
fn a_wrong_secret_and_an_unknown_or_malformed_id_are_refused_alike() {
    let dir = scratch("verify");
    let store = Store::open(&dir).unwrap();
    let enrolled = enroll(&store, "phone");
    let other = enroll(&store, "tablet");
    let id = enrolled.device.id.as_str();
    let secret = enrolled.secret.as_str();
    let unknown = DeviceId::mint().unwrap();

    for (device_id, presented) in [
        (id, other.secret.as_str()),
        (id, &secret[1..]),
        (id, &format!("{secret}0")),
        (id, &secret.to_uppercase()),
        (id, ""),
        (unknown.as_str(), secret),
        ("dev_", secret),
        ("garbage", secret),
        ("", secret),
        (other.device.id.as_str(), secret),
    ] {
        assert_eq!(
            store.verify_device(device_id, presented).unwrap(),
            DeviceVerdict::Refused,
            "{device_id}"
        );
    }
    assert_eq!(
        store.verify_device(id, secret).unwrap(),
        DeviceVerdict::Accepted(enrolled.device.clone())
    );
    assert_eq!(
        store
            .verify_device(other.device.id.as_str(), other.secret.as_str())
            .unwrap(),
        DeviceVerdict::Accepted(other.device.clone())
    );
}

#[test]
fn a_revoke_keeps_its_first_time_and_a_revoked_device_is_told_apart_only_with_its_secret() {
    let dir = scratch("revoke");
    let store = Store::open(&dir).unwrap();
    let revoked = enroll(&store, "lost phone");
    let kept = enroll(&store, "laptop");

    let first = store.revoke_device(&revoked.device.id).unwrap();
    let revoked_at = first.revoked_at.expect("revoked");
    assert!(revoked_at >= revoked.device.enrolled_at);
    assert_eq!(
        first,
        Device {
            revoked_at: Some(revoked_at),
            ..revoked.device.clone()
        }
    );
    // A deliberate wall-clock delay, so a second revoke that wrongly wrote
    // its own time would show a later one; the assertion below holds without
    // it and depends on no state the delay waits for.
    thread::sleep(Duration::from_millis(5));
    // A second revoke changes nothing and answers the device as it stands.
    assert_eq!(store.revoke_device(&revoked.device.id).unwrap(), first);
    assert_eq!(
        store.devices().unwrap(),
        [first.clone(), kept.device.clone()]
    );
    assert_eq!(
        store.revoked_device_ids().unwrap(),
        std::slice::from_ref(&revoked.device.id)
    );

    assert_eq!(
        store
            .verify_device(revoked.device.id.as_str(), revoked.secret.as_str())
            .unwrap(),
        DeviceVerdict::Revoked(first.clone())
    );
    assert_eq!(
        store
            .verify_device(revoked.device.id.as_str(), kept.secret.as_str())
            .unwrap(),
        DeviceVerdict::Refused
    );
    assert_eq!(
        store
            .verify_device(kept.device.id.as_str(), kept.secret.as_str())
            .unwrap(),
        DeviceVerdict::Accepted(kept.device.clone())
    );

    // A revoke through another store, as the administrative command beside
    // the daemon, is seen by this one's next read.
    let other = Store::open(&dir).unwrap();
    let second = other.revoke_device(&kept.device.id).unwrap();
    assert!(second.revoked_at.is_some());
    assert_eq!(
        store.revoked_device_ids().unwrap(),
        [revoked.device.id.clone(), kept.device.id.clone()]
    );
    assert!(matches!(
        store.verify_device(kept.device.id.as_str(), kept.secret.as_str()),
        Ok(DeviceVerdict::Revoked(_))
    ));
}

#[test]
fn revoking_an_unknown_device_is_refused_and_changes_nothing() {
    let dir = scratch("revoke-unknown");
    let store = Store::open(&dir).unwrap();
    let kept = enroll(&store, "laptop");
    let unknown = DeviceId::mint().unwrap();
    match store.revoke_device(&unknown).unwrap_err() {
        StoreError::UnknownDevice { id } => assert_eq!(id, unknown),
        other => panic!("expected UnknownDevice, got {other:?}"),
    }
    assert_eq!(store.devices().unwrap(), [kept.device]);
    assert!(store.revoked_device_ids().unwrap().is_empty());
}

#[test]
fn the_terminal_input_grant_is_kept_from_its_first_time_until_revoked() {
    let dir = scratch("terminal-input");
    let store = Store::open(&dir).unwrap();
    let enrolled = enroll(&store, "laptop");
    let other = enroll(&store, "phone");
    assert_eq!(enrolled.device.terminal_input_granted_at, None);
    assert!(!enrolled.device.holds_terminal_input());

    let granted = store.grant_terminal_input(&enrolled.device.id).unwrap();
    let granted_at = granted.terminal_input_granted_at.expect("granted");
    assert!(granted_at >= enrolled.device.enrolled_at);
    assert_eq!(
        granted,
        Device {
            terminal_input_granted_at: Some(granted_at),
            ..enrolled.device.clone()
        }
    );
    assert!(granted.holds_terminal_input());
    // A deliberate wall-clock delay, so a second grant that wrongly wrote its
    // own time would show a later one; the assertion below holds without it
    // and depends on no state the delay waits for.
    thread::sleep(Duration::from_millis(5));
    assert_eq!(
        store.grant_terminal_input(&enrolled.device.id).unwrap(),
        granted
    );
    // The grant is the device's alone.
    assert_eq!(
        store.devices().unwrap(),
        [granted.clone(), other.device.clone()]
    );

    let revoked = store.revoke_terminal_input(&enrolled.device.id).unwrap();
    assert_eq!(revoked, enrolled.device);
    assert!(!revoked.holds_terminal_input());
    // Revoking a grant the device does not hold changes nothing.
    assert_eq!(
        store.revoke_terminal_input(&enrolled.device.id).unwrap(),
        enrolled.device
    );
    assert_eq!(
        store.devices().unwrap(),
        [enrolled.device.clone(), other.device.clone()]
    );
}

#[test]
fn a_revoked_device_holds_no_terminal_input_grant() {
    let dir = scratch("terminal-input-revoked");
    let store = Store::open(&dir).unwrap();
    let enrolled = enroll(&store, "laptop");
    let granted = store.grant_terminal_input(&enrolled.device.id).unwrap();
    assert!(granted.holds_terminal_input());

    let revoked = store.revoke_device(&enrolled.device.id).unwrap();
    // The record keeps the grant's time, and the device holds no grant.
    assert_eq!(
        revoked.terminal_input_granted_at,
        granted.terminal_input_granted_at
    );
    assert!(revoked.revoked_at.is_some());
    assert!(!revoked.holds_terminal_input());
    // Granting it again changes nothing that counts.
    let again = store.grant_terminal_input(&enrolled.device.id).unwrap();
    assert_eq!(again, revoked);
    assert!(!again.holds_terminal_input());
    assert!(
        store
            .devices()
            .unwrap()
            .iter()
            .all(|device| !device.holds_terminal_input())
    );
}

#[test]
fn granting_or_revoking_terminal_input_of_an_unknown_device_is_refused_and_changes_nothing() {
    let dir = scratch("terminal-input-unknown");
    let store = Store::open(&dir).unwrap();
    let kept = enroll(&store, "laptop");
    let unknown = DeviceId::mint().unwrap();
    for refused in [
        store.grant_terminal_input(&unknown),
        store.revoke_terminal_input(&unknown),
    ] {
        match refused.unwrap_err() {
            StoreError::UnknownDevice { id } => assert_eq!(id, unknown),
            other => panic!("expected UnknownDevice, got {other:?}"),
        }
    }
    assert_eq!(store.devices().unwrap(), [kept.device]);
}

#[test]
fn the_devices_table_keeps_32_byte_digests_and_revocations() {
    let dir = scratch("constraints");
    let store = Store::open(&dir).unwrap();
    let enrolled = enroll(&store, "laptop");
    store.revoke_device(&enrolled.device.id).unwrap();
    let connection = raw(&dir);
    let id = enrolled.device.id.as_str();

    // Writes that bypass the store are held to the same rules.
    for update in [
        "UPDATE devices SET secret_hash = zeroblob(32) WHERE id = ?1",
        "UPDATE devices SET secret_hash = NULL WHERE id = ?1",
        "UPDATE devices SET revoked_at = NULL WHERE id = ?1",
        "UPDATE devices SET revoked_at = revoked_at + 1 WHERE id = ?1",
    ] {
        assert!(connection.execute(update, [id]).is_err(), "{update}");
    }
    let insert = |hash: Value| {
        let device = DeviceId::mint().unwrap();
        connection.execute(
            "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'dev', 1)",
            [device.as_str()],
        )?;
        connection.execute(
            "INSERT INTO devices (id, name, enrolled_at, revoked_at, secret_hash) \
             VALUES (?1, 'hand-made', 1, NULL, ?2)",
            rusqlite::params![device.as_str(), hash],
        )
    };
    for refused in [
        Value::Blob(vec![1; 31]),
        Value::Blob(vec![1; 33]),
        Value::Text("x".repeat(32)),
    ] {
        assert!(insert(refused.clone()).is_err(), "{refused:?}");
    }
    assert!(insert(Value::Blob(vec![1; 32])).is_ok());
    // A row without a digest, which no version 4 store has, is accepted by
    // the table and never verifies.
    let without: DeviceId = {
        let device = DeviceId::mint().unwrap();
        connection
            .execute(
                "INSERT INTO minted_ids (id, kind, minted_at) VALUES (?1, 'dev', 1)",
                [device.as_str()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO devices (id, name, enrolled_at, revoked_at) \
                 VALUES (?1, 'legacy', 1, NULL)",
                [device.as_str()],
            )
            .unwrap();
        device
    };
    for presented in ["", "anything", enrolled.secret.as_str()] {
        assert_eq!(
            store.verify_device(without.as_str(), presented).unwrap(),
            DeviceVerdict::Refused
        );
    }
}

#[test]
fn the_database_and_its_wal_hold_no_raw_token_or_secret() {
    let dir = scratch("no-raw-secrets");
    let store = Store::open(&dir).unwrap();
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    let unused = store.issue_enrollment_token(HOUR).unwrap();
    let enrolled = store
        .enroll_device(issued.token.as_str(), "laptop")
        .unwrap();
    let (_, token_random) = issued
        .token
        .as_str()
        .split_once(TOKEN_ID_SEPARATOR)
        .unwrap();
    let (_, unused_random) = unused
        .token
        .as_str()
        .split_once(TOKEN_ID_SEPARATOR)
        .unwrap();

    // Read while the store is open, before a checkpoint can move or
    // truncate the WAL.
    let database = dir.join(DATABASE_FILE);
    let mut bytes = fs::read(&database).unwrap();
    bytes.extend(fs::read(side_file(&database, "-wal")).unwrap());
    // The digests are written, so the search looks at the right bytes.
    assert!(contains(&bytes, &enrolled.secret.hash()));
    assert!(contains(&bytes, &issued.token.hash()));
    for (what, secret) in [
        ("the used token", issued.token.as_str()),
        ("the used token's random part", token_random),
        ("the unused token", unused.token.as_str()),
        ("the unused token's random part", unused_random),
        ("the device secret", enrolled.secret.as_str()),
    ] {
        assert!(
            !contains(&bytes, secret.as_bytes()),
            "{what} is in the store files"
        );
        assert!(
            !contains(&bytes, secret.to_uppercase().as_bytes()),
            "{what} is in the store files in upper case"
        );
    }
    let stored_hash: Option<Vec<u8>> = raw(&dir)
        .query_row(
            "SELECT secret_hash FROM devices WHERE id = ?1",
            [enrolled.device.id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
        .flatten();
    assert_eq!(
        stored_hash.as_deref(),
        Some(&device_auth::hash(enrolled.secret.as_str())[..])
    );

    // The records and their debug forms hide the token and the secret.
    for debug in [format!("{issued:?}"), format!("{enrolled:?}")] {
        assert!(!debug.contains(token_random), "{debug}");
        assert!(!debug.contains(enrolled.secret.as_str()), "{debug}");
    }
}
