//! The enrolled devices of the remote listener, with no transport:
//! enrolling a device with an enrollment token, listing and revoking
//! devices, checking a presented device credential, and the revocation
//! watch that ends the event streams of a revoked device.
//!
//! # Enrolling
//!
//! [`Service::enroll_device`] hands the presented token and the device's
//! name to [`Store::enroll_device`](crate::store::Store::enroll_device),
//! whose one immediate transaction checks the token, draws the device's
//! secret, records the device with the secret's digest and marks the token
//! used.
//! The answer holds the secret, the one time it is shown; the store keeps
//! only its digest.
//! It is not a keyed write: a stored response would hold the secret, so a
//! retry with the same token is refused with `enrollment_token_used`.
//! The store's refusals keep their own codes: `enrollment_token_invalid`,
//! `enrollment_token_used` and `enrollment_token_expired`, none of which
//! creates a device, and `invalid_request` for a blank name.
//!
//! # Authenticating
//!
//! [`Service::authenticate_device`] reads the device from the store on a
//! blocking thread for every request: an unknown device ID and a wrong
//! secret are both `unauthenticated`, with the same message, and the right
//! secret of a revoked device is `device_revoked`.
//! Since the store is read every time, a revocation, by this process or by
//! `noetaxisd device revoke` beside it, refuses the device's next request.
//!
//! # The revocation watch
//!
//! An event stream outlives the request that opened it, so the service also
//! keeps the set of revoked devices it knows of in a `watch` channel, and a
//! stream of a device waits on [`Service::revoked`] beside its events.
//! The set grows in two ways:
//!
//! - [`Service::revoke_device`] adds the device as soon as the store
//!   committed its revocation;
//! - [`Service::follow_revocations`], which the remote listener runs, reads
//!   the revoked devices from the store every [`EXTERNAL_COMMIT_CHECK`], so
//!   a revocation committed by another process reaches the open streams
//!   within that time, without a restart.
//!
//! Devices are never unrevoked, so the set only grows.

use std::collections::HashSet;
use std::future::pending;

use noetaxis_protocol::{
    self as protocol, EnrollRequest, EnrollResponse, ErrorBody, ErrorCode, ListDevicesResponse,
    RevokeDeviceResponse,
};
use tokio::sync::watch;
use tokio::time::{self, MissedTickBehavior};

use super::{EXTERNAL_COMMIT_CHECK, Lifecycle, Phase, Service, store_error};
use crate::id::DeviceId;
use crate::store::{self, DeviceVerdict};

/// The devices this process knows to be revoked; see "The revocation
/// watch" in the module documentation.
#[derive(Debug)]
pub(super) struct Revocations(watch::Sender<HashSet<DeviceId>>);

impl Default for Revocations {
    fn default() -> Self {
        Self(watch::Sender::new(HashSet::new()))
    }
}

impl Revocations {
    /// Adds `revoked` to the set, waking the streams waiting on a device
    /// that was not in it yet.
    fn raise(&self, revoked: impl IntoIterator<Item = DeviceId>) {
        self.0.send_if_modified(|known| {
            let before = known.len();
            known.extend(revoked);
            known.len() > before
        });
    }
}

impl Service {
    /// Enrolls a device with the enrollment token of `request` and answers
    /// its ID and its secret; see "Enrolling" in the module documentation.
    pub async fn enroll_device(&self, request: EnrollRequest) -> Result<EnrollResponse, ErrorBody> {
        let enrolled = self
            .blocking(move |store| {
                store
                    .enroll_device(&request.token, &request.name)
                    .map_err(store_error)
            })
            .await;
        match enrolled {
            Ok(enrolled) => {
                tracing::info!(device_id = %enrolled.device.id, "device enrolled");
                Ok(EnrollResponse {
                    device_id: enrolled.device.id.as_str().to_owned(),
                    device_secret: enrolled.secret.as_str().to_owned(),
                })
            }
            Err(refusal) => {
                tracing::info!(code = refusal.code.as_str(), "enrollment refused");
                Err(refusal)
            }
        }
    }

    /// Every enrolled device, revoked or not, in the order they enrolled,
    /// without a secret or a digest.
    pub async fn list_devices(&self) -> Result<ListDevicesResponse, ErrorBody> {
        self.blocking(|store| {
            let devices = store.devices().map_err(store_error)?;
            Ok(ListDevicesResponse {
                devices: devices.iter().map(protocol_device).collect(),
            })
        })
        .await
    }

    /// Revokes the device `device_id` and answers it as it stands; a device
    /// revoked before keeps its first revocation time.
    ///
    /// Once the store committed it, the device's open event streams are
    /// told at once; see "The revocation watch" in the module documentation.
    pub async fn revoke_device(&self, device_id: &str) -> Result<RevokeDeviceResponse, ErrorBody> {
        let id = DeviceId::parse(device_id).map_err(|_| {
            ErrorBody::new(
                ErrorCode::UnknownDevice,
                format!("no device has the ID {device_id}"),
            )
        })?;
        let device = self
            .blocking(move |store| store.revoke_device(&id).map_err(store_error))
            .await?;
        self.revocations.raise([device.id.clone()]);
        tracing::info!(device_id = %device.id, "device revoked");
        Ok(RevokeDeviceResponse {
            device: protocol_device(&device),
        })
    }

    /// The enrolled, unrevoked device that `device_id` and `secret` name,
    /// as a request presented them; see "Authenticating" in the module
    /// documentation.
    pub async fn authenticate_device(
        &self,
        device_id: &str,
        secret: &str,
    ) -> Result<DeviceId, ErrorBody> {
        let (device_id, secret) = (device_id.to_owned(), secret.to_owned());
        let verdict = self
            .blocking(move |store| {
                store
                    .verify_device(&device_id, &secret)
                    .map_err(store_error)
            })
            .await?;
        match verdict {
            DeviceVerdict::Accepted(device) => Ok(device.id),
            DeviceVerdict::Refused => Err(ErrorBody::new(
                ErrorCode::Unauthenticated,
                "the request carries no valid device credential",
            )),
            DeviceVerdict::Revoked(device) => {
                let refusal = ErrorBody::new(
                    ErrorCode::DeviceRevoked,
                    format!("device {} was revoked", device.id),
                );
                self.revocations.raise([device.id]);
                Err(refusal)
            }
        }
    }

    /// Resolves once the service knows `device` to be revoked.
    pub async fn revoked(&self, device: &DeviceId) {
        let mut known = self.revocations.0.subscribe();
        if known
            .wait_for(|revoked| revoked.contains(device))
            .await
            .is_err()
        {
            // The service is gone, and its set can no longer grow.
            pending::<()>().await;
        }
    }

    /// Reads the revoked devices from the store every
    /// [`EXTERNAL_COMMIT_CHECK`] and adds them to the revocation watch,
    /// until the service is going away; see "The revocation watch" in the
    /// module documentation.
    pub async fn follow_revocations(&self) {
        let mut phase = self.lifecycle.phase.subscribe();
        let mut check = time::interval(EXTERNAL_COMMIT_CHECK);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = Lifecycle::reached(&mut phase, Phase::GoingAway) => return,
                _ = check.tick() => {}
            }
            let read = self
                .blocking(|store| store.revoked_device_ids().map_err(store_error))
                .await;
            match read {
                Ok(revoked) => self.revocations.raise(revoked),
                // The next check reads again.
                Err(error) => tracing::warn!(
                    code = error.code.as_str(),
                    error = %error.message,
                    "cannot read the revoked devices"
                ),
            }
        }
    }
}

/// The protocol form of a stored device, which holds no secret.
fn protocol_device(device: &store::Device) -> protocol::Device {
    protocol::Device {
        id: device.id.as_str().to_owned(),
        name: device.name.clone(),
        enrolled_at: device.enrolled_at,
        revoked_at: device.revoked_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_revocation_set_wakes_its_watchers_only_when_it_grows() {
        let revocations = Revocations::default();
        let mut watcher = revocations.0.subscribe();
        let first = DeviceId::mint().unwrap();
        let second = DeviceId::mint().unwrap();
        revocations.raise([first.clone()]);
        assert!(watcher.has_changed().unwrap());
        assert!(watcher.borrow_and_update().contains(&first));
        revocations.raise([first.clone()]);
        revocations.raise([]);
        assert!(!watcher.has_changed().unwrap());
        revocations.raise([first.clone(), second.clone()]);
        assert!(watcher.has_changed().unwrap());
        let known = watcher.borrow_and_update();
        assert!(known.contains(&first) && known.contains(&second));
    }

    #[test]
    fn devices_revoked_together_are_all_in_the_revocation_set() {
        let revocations = Revocations::default();
        let revoked = [
            DeviceId::mint().unwrap(),
            DeviceId::mint().unwrap(),
            DeviceId::mint().unwrap(),
        ];
        revocations.raise(revoked.clone());
        assert_eq!(*revocations.0.borrow(), HashSet::from(revoked));
    }
}
