//! The store's writes and reads of enrolled devices and their enrollment
//! tokens.
//!
//! Devices belong to the daemon, not to a workspace, so these writes advance
//! no workspace's sequence and record no event; each is one
//! `BEGIN IMMEDIATE` transaction that commits only when it succeeds, so a
//! refused write leaves the store as it was.
//! A refused enrollment takes no write transaction at all (see
//! "Enrollment").
//!
//! # Enrollment tokens
//!
//! [`Store::issue_enrollment_token`] mints an `enr_` ID, draws the token
//! ([`EnrollmentToken`], which starts with that ID) and records only its
//! SHA-256 digest with when it was issued and when it expires.
//! A token is valid while the time is before its expiry; a token issued
//! with a zero lifetime is already expired.
//!
//! # Enrollment
//!
//! [`Store::enroll_device`] looks the presented token up by the ID it starts
//! with and compares its digest with the stored one in constant time; a
//! token that names no ID or an unknown one is compared against a dummy
//! digest, so each is refused after the same work as a wrong token.
//! It is refused with [`StoreError::EnrollmentTokenInvalid`] when it does
//! not match, [`StoreError::EnrollmentTokenUsed`] when it enrolled a device
//! before, and [`StoreError::EnrollmentTokenExpired`] when it is past its
//! expiry; a matching token is checked in that order.
//!
//! Enrollment runs in two phases.
//! The read phase looks the token up and checks it in a read transaction of
//! the reader connection, which takes no write lock, so a refused token is
//! answered without waiting for a write another connection holds and
//! without holding up the writes behind it.
//! The reader connection is released before the write phase starts.
//! The write phase runs only for a token that passed: in one
//! `BEGIN IMMEDIATE` transaction, it looks the token up and checks it again,
//! with the same comparison and in the same order, then mints a `dev_` ID,
//! draws the device's secret ([`DeviceSecret`]), records the device with the
//! secret's digest and marks the token used by that device, only where it
//! is not used yet.
//! The transaction holds SQLite's write lock from its start, so of two
//! enrollments with one token, in this process or another, exactly one
//! enrolls a device and the other finds the token used; a token that another
//! enrollment used, or that expired, between the two phases is refused by
//! the second check.
//!
//! # Devices
//!
//! [`Store::verify_device`] answers whether a presented device ID and
//! secret name an enrolled device, comparing digests in constant time and
//! against a dummy digest for an ID that is malformed or unknown; an unknown
//! ID and a wrong secret get the same answer ([`DeviceVerdict::Refused`]),
//! and only the right secret of a revoked device gets
//! [`DeviceVerdict::Revoked`].
//! [`Store::revoke_device`] records when a device was revoked, once: a later
//! revoke keeps the first time.
//! [`Store::devices`] lists the devices and [`Store::revoked_device_ids`]
//! the revoked ones; neither reads a digest.
//!
//! # The terminal input grant
//!
//! [`Store::grant_terminal_input`] records when an administrator granted a
//! device remote terminal input, once: a later grant keeps the first time.
//! [`Store::revoke_terminal_input`] clears it.
//! Both refuse an unknown device with [`StoreError::UnknownDevice`] and
//! change nothing for it.
//! A revoked device holds no grant, whatever its record says
//! ([`Device::holds_terminal_input`]).

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{Store, StoreError, at, mint, query_rows, stored_id, unix_millis};
use crate::device_auth::{self, DeviceSecret, EnrollmentToken, SecretHash};
use crate::id::{DeviceId, EnrollmentTokenId, IdKind};

/// An enrolled device, as the store records it, without its secret or the
/// secret's digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Its ID.
    pub id: DeviceId,
    /// The display name it enrolled with.
    pub name: String,
    /// When it enrolled, in Unix milliseconds.
    pub enrolled_at: i64,
    /// When it was first revoked, in Unix milliseconds; `None` while it may
    /// connect.
    pub revoked_at: Option<i64>,
    /// When an administrator granted it remote terminal input, in Unix
    /// milliseconds; `None` for no grant.
    /// A revoked device holds no grant whatever this says; see
    /// [`Device::holds_terminal_input`].
    pub terminal_input_granted_at: Option<i64>,
}

impl Device {
    /// Whether the device holds the terminal input grant: an administrator
    /// granted it and did not revoke the grant since, and the device is not
    /// revoked.
    pub fn holds_terminal_input(&self) -> bool {
        self.revoked_at.is_none() && self.terminal_input_granted_at.is_some()
    }
}

/// An enrollment token the store just issued, with its text, which the
/// store does not keep.
#[derive(Debug)]
pub struct IssuedEnrollmentToken {
    /// The token's ID, which its text starts with.
    pub id: EnrollmentTokenId,
    /// The token; its `Debug` hides it.
    pub token: EnrollmentToken,
    /// When it was issued, in Unix milliseconds.
    pub created_at: i64,
    /// When it expires, in Unix milliseconds: it is valid before then.
    pub expires_at: i64,
}

/// A device the store just enrolled, with its secret, which the store does
/// not keep.
#[derive(Debug)]
pub struct EnrolledDevice {
    /// The device.
    pub device: Device,
    /// Its secret; its `Debug` hides it.
    pub secret: DeviceSecret,
}

/// The answer to a presented device credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceVerdict {
    /// The credential names an enrolled device that is not revoked.
    Accepted(Device),
    /// The device ID is malformed or unknown, or the secret is wrong; the
    /// two are not told apart.
    Refused,
    /// The credential names a revoked device with its right secret.
    Revoked(Device),
}

impl Store {
    /// Issues an enrollment token valid for `lifetime` from now and records
    /// its digest; see "Enrollment tokens" in the module documentation.
    pub fn issue_enrollment_token(
        &self,
        lifetime: Duration,
    ) -> Result<IssuedEnrollmentToken, StoreError> {
        self.write_unsequenced(|transaction, path| {
            let created_at = unix_millis();
            let lifetime = i64::try_from(lifetime.as_millis()).unwrap_or(i64::MAX);
            let expires_at = created_at.saturating_add(lifetime);
            let id: EnrollmentTokenId = mint(transaction, path, IdKind::Enrollment, created_at)?;
            let token = EnrollmentToken::draw(&id).map_err(StoreError::Random)?;
            transaction
                .execute(
                    "INSERT INTO enrollment_tokens \
                     (id, token_hash, created_at, expires_at, used_at, device_id) \
                     VALUES (?1, ?2, ?3, ?4, NULL, NULL)",
                    params![id.as_str(), &token.hash()[..], created_at, expires_at],
                )
                .map_err(at(path, "record the enrollment token"))?;
            Ok(IssuedEnrollmentToken {
                id,
                token,
                created_at,
                expires_at,
            })
        })
    }

    /// Enrolls a device named `name` with the enrollment token `token`, as
    /// presented, and returns it with its new secret; see "Enrollment" in
    /// the module documentation.
    ///
    /// A blank name is refused with [`StoreError::EmptyDeviceName`] before
    /// the token is looked at.
    pub fn enroll_device(&self, token: &str, name: &str) -> Result<EnrolledDevice, StoreError> {
        if name.trim().is_empty() {
            return Err(StoreError::EmptyDeviceName);
        }
        let presented = device_auth::hash(token);
        // The read phase: a refused token is answered from the reader
        // connection, which is released before the write phase starts.
        self.read(|connection, path| {
            admit_token(connection, path, token, &presented, unix_millis()).map(drop)
        })?;
        // The write phase, for a token that passed: it is checked again under
        // the write lock, as another enrollment may have used it or it may
        // have expired since.
        self.write_unsequenced(|transaction, path| {
            let now = unix_millis();
            let id = admit_token(transaction, path, token, &presented, now)?;
            let device_id: DeviceId = mint(transaction, path, IdKind::Device, now)?;
            let secret = DeviceSecret::draw().map_err(StoreError::Random)?;
            transaction
                .execute(
                    "INSERT INTO devices (id, name, enrolled_at, revoked_at, secret_hash) \
                     VALUES (?1, ?2, ?3, NULL, ?4)",
                    params![device_id.as_str(), name, now, &secret.hash()[..]],
                )
                .map_err(at(path, "record the device"))?;
            let marked = transaction
                .execute(
                    "UPDATE enrollment_tokens SET used_at = ?2, device_id = ?3 \
                     WHERE id = ?1 AND used_at IS NULL",
                    params![id.as_str(), now, device_id.as_str()],
                )
                .map_err(at(path, "mark the enrollment token used"))?;
            if marked != 1 {
                return Err(StoreError::EnrollmentTokenUsed { id });
            }
            Ok(EnrolledDevice {
                device: Device {
                    id: device_id,
                    name: name.to_owned(),
                    enrolled_at: now,
                    revoked_at: None,
                    terminal_input_granted_at: None,
                },
                secret,
            })
        })
    }

    /// Whether `device_id` and `secret`, as a request presented them, name
    /// an enrolled device; see "Devices" in the module documentation.
    pub fn verify_device(
        &self,
        device_id: &str,
        secret: &str,
    ) -> Result<DeviceVerdict, StoreError> {
        let presented = device_auth::hash(secret);
        let id = DeviceId::parse(device_id).ok();
        self.read(|connection, path| {
            let stored = match &id {
                Some(id) => connection
                    .query_row(
                        &format!("SELECT {DEVICE_COLUMNS}, secret_hash FROM devices WHERE id = ?1"),
                        [id.as_str()],
                        |row| Ok((device_row(row)?, row.get::<_, Option<Vec<u8>>>(5)?)),
                    )
                    .optional()
                    .map_err(at(path, "read the device"))?,
                None => None,
            };
            let matches = device_auth::hash_matches(
                stored.as_ref().and_then(|(_, hash)| hash.as_deref()),
                &presented,
            );
            let (Some((row, _)), true) = (stored, matches) else {
                return Ok(DeviceVerdict::Refused);
            };
            let device = device_from(path, row)?;
            Ok(if device.revoked_at.is_some() {
                DeviceVerdict::Revoked(device)
            } else {
                DeviceVerdict::Accepted(device)
            })
        })
    }

    /// Revokes the device `id` and returns it as it stands.
    ///
    /// A device revoked before keeps the time of its first revoke; an
    /// unknown device is refused with [`StoreError::UnknownDevice`].
    pub fn revoke_device(&self, id: &DeviceId) -> Result<Device, StoreError> {
        self.write_unsequenced(|transaction, path| {
            transaction
                .execute(
                    "UPDATE devices SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                    params![id.as_str(), unix_millis()],
                )
                .map_err(at(path, "revoke the device"))?;
            require_device(transaction, path, id)
        })
    }

    /// Grants the device `id` remote terminal input and returns it as it
    /// stands; see "The terminal input grant" in the module documentation.
    ///
    /// A device granted before keeps the time of its first grant; an
    /// unknown device is refused with [`StoreError::UnknownDevice`].
    pub fn grant_terminal_input(&self, id: &DeviceId) -> Result<Device, StoreError> {
        self.write_unsequenced(|transaction, path| {
            transaction
                .execute(
                    "UPDATE devices SET terminal_input_granted_at = ?2 \
                     WHERE id = ?1 AND terminal_input_granted_at IS NULL",
                    params![id.as_str(), unix_millis()],
                )
                .map_err(at(path, "grant the device terminal input"))?;
            require_device(transaction, path, id)
        })
    }

    /// Revokes the terminal input grant of the device `id` and returns it as
    /// it stands; a device without a grant is left as it is.
    ///
    /// An unknown device is refused with [`StoreError::UnknownDevice`].
    pub fn revoke_terminal_input(&self, id: &DeviceId) -> Result<Device, StoreError> {
        self.write_unsequenced(|transaction, path| {
            transaction
                .execute(
                    "UPDATE devices SET terminal_input_granted_at = NULL WHERE id = ?1",
                    [id.as_str()],
                )
                .map_err(at(path, "revoke the terminal input grant of the device"))?;
            require_device(transaction, path, id)
        })
    }

    /// Every enrolled device, revoked or not, in the order they enrolled.
    pub fn devices(&self) -> Result<Vec<Device>, StoreError> {
        self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "list the devices",
                &format!("SELECT {DEVICE_COLUMNS} FROM devices ORDER BY enrolled_at, rowid"),
                [],
                device_row,
                device_from,
            )
        })
    }

    /// The IDs of the revoked devices, in the order they were revoked.
    pub fn revoked_device_ids(&self) -> Result<Vec<DeviceId>, StoreError> {
        self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "list the revoked devices",
                "SELECT id FROM devices WHERE revoked_at IS NOT NULL ORDER BY revoked_at, rowid",
                [],
                |row| row.get::<_, String>(0),
                |path, id| stored_id(path, &id),
            )
        })
    }
}

/// Looks the enrollment token `token`, as presented with the digest
/// `presented`, up by the ID it starts with and returns that ID when the
/// token may enroll a device at `now`; see "Enrollment" in the module
/// documentation.
///
/// The digests are compared in every case, against a dummy one when the
/// token names no ID or an unknown one, so each refusal costs the same work.
fn admit_token(
    connection: &Connection,
    path: &Path,
    token: &str,
    presented: &SecretHash,
    now: i64,
) -> Result<EnrollmentTokenId, StoreError> {
    let id = EnrollmentToken::id_of(token);
    let stored = match &id {
        Some(id) => connection
            .query_row(
                "SELECT token_hash, expires_at, used_at FROM enrollment_tokens WHERE id = ?1",
                [id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(at(path, "read the enrollment token"))?,
        None => None,
    };
    let matches = device_auth::hash_matches(
        stored.as_ref().map(|(hash, _, _)| hash.as_slice()),
        presented,
    );
    let (Some(id), Some((_, expires_at, used_at)), true) = (id, stored, matches) else {
        return Err(StoreError::EnrollmentTokenInvalid);
    };
    if used_at.is_some() {
        return Err(StoreError::EnrollmentTokenUsed { id });
    }
    if now >= expires_at {
        return Err(StoreError::EnrollmentTokenExpired { id, expires_at });
    }
    Ok(id)
}

/// The device `id`, or [`StoreError::UnknownDevice`].
fn require_device(
    connection: &Connection,
    path: &Path,
    id: &DeviceId,
) -> Result<Device, StoreError> {
    query_rows(
        connection,
        path,
        "read the device",
        &format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE id = ?1"),
        [id.as_str()],
        device_row,
        device_from,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| StoreError::UnknownDevice { id: id.clone() })
}

const DEVICE_COLUMNS: &str = "id, name, enrolled_at, revoked_at, terminal_input_granted_at";

type DeviceRow = (String, String, i64, Option<i64>, Option<i64>);

fn device_row(row: &Row<'_>) -> rusqlite::Result<DeviceRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn device_from(path: &Path, row: DeviceRow) -> Result<Device, StoreError> {
    let (id, name, enrolled_at, revoked_at, terminal_input_granted_at) = row;
    Ok(Device {
        id: stored_id(path, &id)?,
        name,
        enrolled_at,
        revoked_at,
        terminal_input_granted_at,
    })
}
