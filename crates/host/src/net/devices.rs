//! The devices that joined edualcd, each with a token of its own, and the join codes not used
//! yet: kept by one task, which the lines and this machine's windows ask.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::ipc::pairing::Fingerprint;
use crate::ipc::{
    Auth, Device, DeviceId, DeviceName, DevicesRefused, Invited, Join, JoinCode, Joined, PROTOCOL,
    PairRefused, ShortCode, Slot, Token, Unkept,
};

/// How long a join code is taken after it is made.
const CODE_LASTS: Duration = Duration::from_secs(5 * 60);
/// The most join codes waiting at once: the oldest makes room for a new one.
const MOST_CODES: usize = 8;
/// Wrong short codes in a row after which none is taken or made for [`BLOCKED_FOR`]: each is a
/// guess at one code's words, one in 60 million.
const MOST_WRONG: u8 = 3;
const BLOCKED_FOR: Duration = Duration::from_secs(15 * 60);
/// Random bytes in a join code, and in a device's token.
const CODE_BYTES: usize = 16;
const TOKEN_BYTES: usize = 32;
/// Asks waiting for the keeper.
const QUEUE: usize = 64;

/// edualcd's keeper of devices, as the lines and the windows reach it.
#[derive(Debug, Clone)]
pub struct Devices(mpsc::Sender<Ask>);

/// A device's line, let in: it is to be cut once [`Kept::forgotten`] returns.
#[derive(Debug)]
pub(crate) struct Kept(watch::Receiver<()>);

impl Kept {
    /// Returns as the device is forgotten, or edualcd's keeper of devices stops.
    pub(crate) async fn forgotten(&mut self) {
        // The keeper sends nothing: it drops the device's sender as it forgets it.
        while self.0.changed().await.is_ok() {}
    }
}

#[derive(Debug)]
enum Ask {
    Admit {
        auth: Auth,
        protocol: u32,
        fingerprint: Fingerprint,
        reply: oneshot::Sender<Option<Kept>>,
    },
    Join {
        join: Join,
        reply: oneshot::Sender<Option<Joined>>,
    },
    Code {
        slot: Slot,
        reply: oneshot::Sender<Result<ShortCode, PairRefused>>,
    },
    Wrong {
        code: ShortCode,
    },
    Paired {
        code: ShortCode,
        name: DeviceName,
        reply: oneshot::Sender<Result<Joined, PairRefused>>,
    },
    Invite {
        reply: oneshot::Sender<Result<Invited, DevicesRefused>>,
    },
    List {
        reply: oneshot::Sender<Result<Vec<Device>, DevicesRefused>>,
    },
    Forget {
        device: DeviceId,
        reply: oneshot::Sender<Result<(), DevicesRefused>>,
    },
}

impl Devices {
    /// Starts the keeper of the devices kept at `path`, on the runtime this is called in.
    /// `serving` says whether a device can reach edualcd at all, and so whether a join code is
    /// of any use.
    #[must_use]
    pub fn start(path: PathBuf, serving: bool) -> Self {
        let (asks, taken) = mpsc::channel(QUEUE);
        tokio::spawn(Keeper::load(path, serving).run(taken));
        Self(asks)
    }

    /// Returns the device's line's hold if `auth` proves the device's token for `protocol`
    /// and the certificate `fingerprint`.
    pub(crate) async fn admit(
        &self,
        auth: Auth,
        protocol: u32,
        fingerprint: Fingerprint,
    ) -> Option<Kept> {
        let (reply, answer) = oneshot::channel();
        let ask = Ask::Admit {
            auth,
            protocol,
            fingerprint,
            reply,
        };
        self.0.send(ask).await.ok()?;
        answer.await.ok().flatten()
    }

    /// Takes `join`'s code, once, and returns the new device's id and token.
    pub(crate) async fn join(&self, join: Join) -> Option<Joined> {
        let (reply, answer) = oneshot::channel();
        self.0.send(Ask::Join { join, reply }).await.ok()?;
        answer.await.ok().flatten()
    }

    /// Returns the short code waiting in `slot`, for a device that pairs with it.
    pub(crate) async fn code(&self, slot: Slot) -> Result<ShortCode, PairRefused> {
        let (reply, answer) = oneshot::channel();
        self.0
            .send(Ask::Code { slot, reply })
            .await
            .map_err(|_stopped| PairRefused::NotKept)?;
        answer.await.map_err(|_stopped| PairRefused::NotKept)?
    }

    /// Spends `code`, which a device got wrong, and counts it against the codes to come.
    pub(crate) async fn wrong(&self, code: ShortCode) {
        if self.0.send(Ask::Wrong { code }).await.is_err() {
            tracing::debug!("a wrong code told to a keeper of devices that has stopped");
        }
    }

    /// Takes `code`, once, for the device `name`, which proved it knows it, and returns the
    /// device's id and token.
    pub(crate) async fn paired(
        &self,
        code: ShortCode,
        name: DeviceName,
    ) -> Result<Joined, PairRefused> {
        let (reply, answer) = oneshot::channel();
        self.0
            .send(Ask::Paired { code, name, reply })
            .await
            .map_err(|_stopped| PairRefused::NotKept)?;
        answer.await.map_err(|_stopped| PairRefused::NotKept)?
    }

    /// Makes a join code.
    pub(crate) async fn invite(&self) -> Result<Invited, DevicesRefused> {
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::Invite { reply }, answer).await
    }

    pub(crate) async fn list(&self) -> Result<Vec<Device>, DevicesRefused> {
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::List { reply }, answer).await
    }

    /// Forgets `device`, and cuts its lines. A device not known is forgotten already.
    pub(crate) async fn forget(&self, device: DeviceId) -> Result<(), DevicesRefused> {
        let (reply, answer) = oneshot::channel();
        self.ask(Ask::Forget { device, reply }, answer).await
    }

    async fn ask<T>(
        &self,
        ask: Ask,
        answer: oneshot::Receiver<Result<T, DevicesRefused>>,
    ) -> Result<T, DevicesRefused> {
        self.0
            .send(ask)
            .await
            .map_err(|_stopped| DevicesRefused::Stopped)?;
        answer.await.map_err(|_stopped| DevicesRefused::Stopped)?
    }
}

/// What `devices.json` holds.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    /// The id given last: a forgotten device's isn't given again.
    last: DeviceId,
    devices: Vec<Joiner>,
}

/// A device that joined, with its token.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Joiner {
    id: DeviceId,
    name: DeviceName,
    joined: SystemTime,
    token: Token,
}

#[derive(Debug, thiserror::Error)]
enum Unsaved {
    #[error(transparent)]
    State(#[from] super::state::Error),
    #[error("{path} doesn't read: {source}")]
    Unreadable {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("couldn't write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl From<Unsaved> for DevicesRefused {
    fn from(unsaved: Unsaved) -> Self {
        Self::Unkept(Unkept(unsaved.to_string()))
    }
}

/// The task that owns the devices and the join codes.
#[derive(Debug)]
struct Keeper {
    path: PathBuf,
    serving: bool,
    /// The devices, or why they didn't read: then no device is let in.
    registry: Result<Registry, Unkept>,
    /// Each device's lines hold a receiver of its sender; dropped, the lines end.
    lines: std::collections::BTreeMap<DeviceId, watch::Sender<()>>,
    /// Oldest first.
    codes: Vec<Waiting>,
    guard: Guard,
}

/// The codes of one invitation, either of which a device joins with once, and until when.
#[derive(Debug)]
struct Waiting {
    code: JoinCode,
    short: ShortCode,
    until: Instant,
}

/// Whether short codes are taken, after how many wrong ones in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Guard {
    Taking { wrong: u8 },
    Blocked { until: Instant },
}

impl Guard {
    /// Returns until when codes aren't taken or made, if they aren't at `now`.
    fn blocked(&mut self, now: Instant) -> Option<Instant> {
        match *self {
            Self::Blocked { until } if until > now => Some(until),
            Self::Blocked { .. } => {
                *self = Self::Taking { wrong: 0 };
                None
            }
            Self::Taking { .. } => None,
        }
    }
}

impl Keeper {
    fn load(path: PathBuf, serving: bool) -> Self {
        let registry = read(&path).map_err(|error| {
            tracing::error!(%error, "edualcd's devices don't read: none is let in");
            Unkept(error.to_string())
        });
        Self {
            path,
            serving,
            registry,
            lines: std::collections::BTreeMap::new(),
            codes: Vec::new(),
            guard: Guard::Taking { wrong: 0 },
        }
    }

    async fn run(mut self, mut asks: mpsc::Receiver<Ask>) {
        while let Some(ask) = asks.recv().await {
            let now = Instant::now();
            match ask {
                Ask::Admit {
                    auth,
                    protocol,
                    fingerprint,
                    reply,
                } => answer(reply, self.admit(&auth, protocol, fingerprint)),
                Ask::Join { join, reply } => answer(reply, self.join(join, now)),
                Ask::Code { slot, reply } => answer(reply, self.code(slot, now)),
                Ask::Wrong { code } => self.wrong(&code, now),
                Ask::Paired { code, name, reply } => answer(reply, self.paired(&code, &name, now)),
                Ask::Invite { reply } => answer(reply, self.invite(now)),
                Ask::List { reply } => answer(reply, self.list()),
                Ask::Forget { device, reply } => answer(reply, self.forget(device)),
            }
        }
    }

    fn admit(&mut self, auth: &Auth, protocol: u32, fingerprint: Fingerprint) -> Option<Kept> {
        let registry = self.registry.as_ref().ok()?;
        let joiner = registry
            .devices
            .iter()
            .find(|joiner| joiner.id == auth.device)?;
        if !auth.verifies(&joiner.token, protocol, fingerprint) {
            return None;
        }
        let lines = self
            .lines
            .entry(joiner.id)
            .or_insert_with(|| watch::Sender::new(()));
        Some(Kept(lines.subscribe()))
    }

    fn join(&mut self, join: Join, now: Instant) -> Option<Joined> {
        let Join {
            protocol,
            code: offered,
            name,
        } = join;
        if protocol != PROTOCOL {
            return None;
        }
        self.expire(now);
        // Taken once the device is kept: a device that isn't may join again with it.
        let taken = self
            .codes
            .iter()
            .position(|waiting| waiting.code == offered)?;
        let joined = self.keep(&name)?;
        self.taken(taken);
        Some(joined)
    }

    /// Returns the short code waiting in `slot`.
    fn code(&mut self, slot: Slot, now: Instant) -> Result<ShortCode, PairRefused> {
        if self.guard.blocked(now).is_some() {
            return Err(PairRefused::Blocked);
        }
        self.expire(now);
        self.codes
            .iter()
            .find(|waiting| waiting.short.slot() == slot)
            .map(|waiting| waiting.short.clone())
            .ok_or(PairRefused::NoCode)
    }

    /// Spends `code`, which a device got wrong; after [`MOST_WRONG`] in a row, every code and
    /// any new one for [`BLOCKED_FOR`].
    fn wrong(&mut self, code: &ShortCode, now: Instant) {
        self.codes.retain(|waiting| waiting.short != *code);
        if self.guard.blocked(now).is_some() {
            return;
        }
        let Guard::Taking { wrong } = self.guard else {
            return;
        };
        let wrong = wrong.saturating_add(1);
        if wrong >= MOST_WRONG {
            self.codes.clear();
            self.guard = Guard::Blocked {
                until: now + BLOCKED_FOR,
            };
            tracing::warn!(
                wrong,
                "wrong codes in a row: no code is taken or made for 15 minutes"
            );
        } else {
            self.guard = Guard::Taking { wrong };
            tracing::info!(wrong, "a device tried a wrong code, which is spent");
        }
    }

    /// Takes `code`, which a device proved it knows, and keeps the device `name`.
    fn paired(
        &mut self,
        code: &ShortCode,
        name: &DeviceName,
        now: Instant,
    ) -> Result<Joined, PairRefused> {
        if self.guard.blocked(now).is_some() {
            return Err(PairRefused::Blocked);
        }
        self.expire(now);
        let taken = self
            .codes
            .iter()
            .position(|waiting| waiting.short == *code)
            .ok_or(PairRefused::NoCode)?;
        let joined = self.keep(name).ok_or(PairRefused::NotKept)?;
        self.taken(taken);
        Ok(joined)
    }

    /// Drops the codes past their time at `now`.
    fn expire(&mut self, now: Instant) {
        self.codes.retain(|waiting| waiting.until > now);
    }

    /// Takes the codes waiting at `taken`, one of which a device joined with: wrong codes
    /// before it count no more.
    fn taken(&mut self, taken: usize) {
        self.codes.remove(taken);
        self.guard = Guard::Taking { wrong: 0 };
    }

    /// Keeps a new device by `name`, and returns its id and token.
    fn keep(&mut self, name: &DeviceName) -> Option<Joined> {
        let registry = self.registry.as_ref().ok()?;
        let token = match random(TOKEN_BYTES) {
            Ok(token) => Token::new(token),
            Err(error) => {
                tracing::error!(%error, "no token for a device that joins");
                return None;
            }
        };
        let id = registry.last.next();
        let mut joined = registry.clone();
        joined.last = id;
        joined.devices.push(Joiner {
            id,
            name: name.clone(),
            joined: SystemTime::now(),
            token: token.clone(),
        });
        if let Err(error) = write(&self.path, &joined) {
            tracing::error!(%error, "a device that joined isn't kept");
            return None;
        }
        tracing::info!(device = %id, %name, "a device joined");
        self.registry = Ok(joined);
        Some(Joined { device: id, token })
    }

    fn invite(&mut self, now: Instant) -> Result<Invited, DevicesRefused> {
        if !self.serving {
            return Err(DevicesRefused::NotServing);
        }
        if let Err(unkept) = &self.registry {
            return Err(refused(unkept));
        }
        if let Some(until) = self.guard.blocked(now) {
            return Err(DevicesRefused::Blocked {
                until: SystemTime::now() + until.saturating_duration_since(now),
            });
        }
        self.expire(now);
        if self.codes.len() >= MOST_CODES {
            self.codes.remove(0);
        }
        let slot = (1..=Slot::HIGHEST)
            .filter_map(Slot::new)
            .find(|slot| {
                self.codes
                    .iter()
                    .all(|waiting| waiting.short.slot() != *slot)
            })
            .expect("fewer codes wait than there are slots");
        let no_random = |error: getrandom::Error| {
            tracing::error!(%error, "no join code");
            DevicesRefused::NoRandom
        };
        let code = JoinCode::new(random(CODE_BYTES).map_err(no_random)?);
        let short = ShortCode::random(slot).map_err(no_random)?;
        self.codes.push(Waiting {
            code: code.clone(),
            short: short.clone(),
            until: now + CODE_LASTS,
        });
        Ok(Invited {
            code,
            short,
            until: SystemTime::now() + CODE_LASTS,
        })
    }

    fn list(&self) -> Result<Vec<Device>, DevicesRefused> {
        let registry = self.registry.as_ref().map_err(refused)?;
        let devices = registry.devices.iter().map(|joiner| Device {
            id: joiner.id,
            name: joiner.name.clone(),
            joined: joiner.joined,
            lines: self.lines.get(&joiner.id).map_or(0, |lines| {
                u32::try_from(lines.receiver_count()).unwrap_or(u32::MAX)
            }),
        });
        Ok(devices.collect())
    }

    fn forget(&mut self, device: DeviceId) -> Result<(), DevicesRefused> {
        let registry = self.registry.as_ref().map_err(refused)?;
        let mut kept = registry.clone();
        kept.devices.retain(|joiner| joiner.id != device);
        if kept.devices.len() != registry.devices.len() {
            write(&self.path, &kept)?;
            self.registry = Ok(kept);
        }
        self.lines.remove(&device);
        Ok(())
    }
}

/// Returns the refusal of a keeper whose devices didn't read.
fn refused(unkept: &Unkept) -> DevicesRefused {
    DevicesRefused::Unkept(unkept.clone())
}

fn answer<T>(reply: oneshot::Sender<T>, answer: T) {
    if reply.send(answer).is_err() {
        tracing::debug!("an ask of the devices' keeper was no longer waited for");
    }
}

/// Reads the devices kept at `path`: none if nothing is kept there yet.
fn read(path: &Path) -> Result<Registry, Unsaved> {
    let Some(bytes) = super::state::read(path)? else {
        return Ok(Registry::default());
    };
    serde_json::from_slice(&bytes).map_err(|source| Unsaved::Unreadable {
        path: path.to_owned(),
        source,
    })
}

/// Keeps `registry` at `path`, which the user alone reads, whole or not at all.
fn write(path: &Path, registry: &Registry) -> Result<(), Unsaved> {
    let bytes = Zeroizing::new(serde_json::to_vec_pretty(registry).map_err(|source| {
        Unsaved::Unreadable {
            path: path.to_owned(),
            source,
        }
    })?);
    crate::replace::replace(path, &bytes, 0o600).map_err(|source| Unsaved::Write {
        path: path.to_owned(),
        source,
    })
}

/// Returns `bytes` random bytes as hexadecimal text.
fn random(bytes: usize) -> Result<String, getrandom::Error> {
    let mut random = Zeroizing::new(vec![0u8; bytes]);
    getrandom::fill(&mut random)?;
    let mut text = String::with_capacity(bytes * 2);
    text.extend(
        random
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0x0f])
            .filter_map(|nibble| char::from_digit(u32::from(nibble), 16)),
    );
    Ok(text)
}

/// A folder of a test's own to keep devices in, gone as it is dropped.
#[cfg(test)]
pub(super) struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    pub(super) fn new(test: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("edualc-devices-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        Self(folder)
    }

    pub(super) fn devices(&self) -> PathBuf {
        self.0.join("devices.json")
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            tracing::debug!(%error, "a scratch folder stays");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint() -> Fingerprint {
        Fingerprint::of(b"edualcd's certificate")
    }

    fn joining(code: JoinCode) -> Join {
        Join {
            protocol: PROTOCOL,
            code,
            name: DeviceName::parse("phone").expect("a name"),
        }
    }

    fn proof(joined: &Joined) -> Auth {
        Auth::bind(joined.device, &joined.token, PROTOCOL, fingerprint())
    }

    fn invited(keeper: &mut Keeper, now: Instant) -> JoinCode {
        keeper.invite(now).expect("a join code").code
    }

    #[test]
    fn a_join_code_lets_one_device_join_once() {
        let scratch = Scratch::new("once");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        let joined = keeper
            .join(joining(code.clone()), now)
            .expect("the code joins");
        assert!(
            keeper
                .admit(&proof(&joined), PROTOCOL, fingerprint())
                .is_some()
        );
        assert_eq!(keeper.join(joining(code), now), None, "taken already");
        let listed = keeper.list().expect("the devices");
        assert_eq!(
            listed.iter().map(|device| device.id).collect::<Vec<_>>(),
            vec![joined.device]
        );
    }

    fn laptop() -> DeviceName {
        DeviceName::parse("laptop").expect("a name")
    }

    /// Pairs the device `laptop` with `code`, as a line does once the device proved it.
    fn pair_laptop(
        keeper: &mut Keeper,
        code: &ShortCode,
        now: Instant,
    ) -> Result<Joined, PairRefused> {
        keeper.paired(code, &laptop(), now)
    }

    fn short(keeper: &mut Keeper, now: Instant) -> ShortCode {
        keeper.invite(now).expect("codes").short
    }

    #[test]
    fn a_short_code_pairs_one_device_and_spends_its_join_code_too() {
        let scratch = Scratch::new("short-once");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let invited = keeper.invite(now).expect("codes");
        assert_eq!(
            keeper.code(invited.short.slot(), now),
            Ok(invited.short.clone())
        );
        let joined = pair_laptop(&mut keeper, &invited.short, now).expect("paired");
        assert!(
            keeper
                .admit(&proof(&joined), PROTOCOL, fingerprint())
                .is_some()
        );
        assert_eq!(
            keeper.code(invited.short.slot(), now),
            Err(PairRefused::NoCode)
        );
        assert_eq!(
            pair_laptop(&mut keeper, &invited.short, now),
            Err(PairRefused::NoCode)
        );
        assert_eq!(keeper.join(joining(invited.code), now), None);
    }

    #[test]
    fn a_join_code_spends_its_short_code_too() {
        let scratch = Scratch::new("long-spends-short");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let invited = keeper.invite(now).expect("codes");
        keeper.join(joining(invited.code), now).expect("joined");
        assert_eq!(
            keeper.code(invited.short.slot(), now),
            Err(PairRefused::NoCode)
        );
    }

    #[test]
    fn waiting_codes_each_have_a_slot_of_their_own() {
        let scratch = Scratch::new("slots");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let mut slots: Vec<Slot> = (0..MOST_CODES)
            .map(|_| short(&mut keeper, now).slot())
            .collect();
        slots.sort();
        slots.dedup();
        assert_eq!(slots.len(), MOST_CODES);
    }

    #[test]
    fn a_wrong_code_is_spent() {
        let scratch = Scratch::new("wrong-spent");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let right = short(&mut keeper, now);
        let other = short(&mut keeper, now);
        keeper.wrong(&right, now);
        assert_eq!(keeper.code(right.slot(), now), Err(PairRefused::NoCode));
        assert_eq!(keeper.code(other.slot(), now), Ok(other));
    }

    #[test]
    fn wrong_codes_in_a_row_void_every_code_and_stop_new_ones_for_a_while() {
        let scratch = Scratch::new("blocked");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let waiting = keeper.invite(now).expect("codes");
        for _ in 0..MOST_WRONG {
            let tried = short(&mut keeper, now);
            keeper.wrong(&tried, now);
        }
        assert_eq!(
            keeper.code(waiting.short.slot(), now),
            Err(PairRefused::Blocked)
        );
        assert_eq!(keeper.join(joining(waiting.code), now), None);
        let later = now + BLOCKED_FOR - Duration::from_secs(1);
        assert!(matches!(
            keeper.invite(later),
            Err(DevicesRefused::Blocked { .. })
        ));
        let after = now + BLOCKED_FOR;
        let invited = keeper.invite(after).expect("codes again");
        assert!(pair_laptop(&mut keeper, &invited.short, after).is_ok());
    }

    #[test]
    fn a_pairing_starts_the_count_of_wrong_codes_again() {
        let scratch = Scratch::new("count-again");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        for _ in 1..MOST_WRONG {
            let tried = short(&mut keeper, now);
            keeper.wrong(&tried, now);
        }
        let right = short(&mut keeper, now);
        pair_laptop(&mut keeper, &right, now).expect("paired");
        for _ in 1..MOST_WRONG {
            let tried = short(&mut keeper, now);
            keeper.wrong(&tried, now);
        }
        assert!(keeper.invite(now).is_ok());
    }

    #[test]
    fn a_code_no_longer_waiting_isnt_taken_though_its_slot_is_used_again() {
        let scratch = Scratch::new("slot-again");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let first = short(&mut keeper, now);
        // It runs out; a new code takes its slot.
        let later = now + CODE_LASTS;
        let next = short(&mut keeper, later);
        assert_eq!(next.slot(), first.slot());
        assert_eq!(
            pair_laptop(&mut keeper, &first, later),
            Err(PairRefused::NoCode)
        );
        assert_eq!(keeper.code(next.slot(), later), Ok(next));
    }

    #[test]
    fn a_wrong_try_spends_its_code_not_a_newer_one_in_its_slot() {
        let scratch = Scratch::new("wrong-only");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let tried = short(&mut keeper, now);
        let later = now + CODE_LASTS;
        let next = short(&mut keeper, later);
        assert_eq!(next.slot(), tried.slot());
        keeper.wrong(&tried, later);
        assert_eq!(keeper.code(next.slot(), later), Ok(next));
    }

    #[test]
    fn a_code_stays_good_while_the_device_that_joins_with_it_isnt_kept() {
        let scratch = Scratch::new("unkept");
        let folder = scratch.0.join("made-later");
        let mut keeper = Keeper::load(folder.join("devices.json"), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        assert_eq!(
            keeper.join(joining(code.clone()), now),
            None,
            "nowhere to keep the device"
        );
        std::fs::create_dir_all(&folder).expect("the folder");
        assert!(keeper.join(joining(code), now).is_some());
    }

    #[test]
    fn a_join_code_expires() {
        let scratch = Scratch::new("expires");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        assert_eq!(keeper.join(joining(code), now + CODE_LASTS), None);
    }

    #[test]
    fn a_code_edualcd_didnt_make_joins_nothing() {
        let scratch = Scratch::new("unmade");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        invited(&mut keeper, now);
        let made_up = JoinCode::new("0123456789abcdef0123456789abcdef".to_owned());
        assert_eq!(keeper.join(joining(made_up), now), None);
    }

    #[test]
    fn only_the_newest_codes_are_taken() {
        let scratch = Scratch::new("newest");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let oldest = invited(&mut keeper, now);
        let newer: Vec<JoinCode> = (1..MOST_CODES).map(|_| invited(&mut keeper, now)).collect();
        let newest = invited(&mut keeper, now);
        assert_eq!(keeper.join(joining(oldest), now), None);
        for code in newer.into_iter().chain([newest]) {
            assert!(keeper.join(joining(code), now).is_some());
        }
    }

    #[test]
    fn a_proof_is_of_the_device_its_token_and_the_certificate() {
        let scratch = Scratch::new("proof");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let first = invited(&mut keeper, now);
        let first = keeper.join(joining(first), now).expect("joined");
        let second = invited(&mut keeper, now);
        let second = keeper.join(joining(second), now).expect("joined");
        assert_ne!(first.device, second.device);

        let wrong_token = Auth::bind(
            first.device,
            &Token::new("a guess".to_owned()),
            PROTOCOL,
            fingerprint(),
        );
        let others_token = Auth::bind(first.device, &second.token, PROTOCOL, fingerprint());
        let other_certificate = Auth::bind(
            first.device,
            &first.token,
            PROTOCOL,
            Fingerprint::of(b"another certificate"),
        );
        let older_protocol = Auth::bind(first.device, &first.token, PROTOCOL - 1, fingerprint());
        for refused in [wrong_token, others_token, other_certificate, older_protocol] {
            assert!(keeper.admit(&refused, PROTOCOL, fingerprint()).is_none());
        }
        assert!(
            keeper
                .admit(&proof(&first), PROTOCOL, fingerprint())
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_forgotten_device_is_cut_off_and_let_in_no_more() {
        let scratch = Scratch::new("forgotten");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        let joined = keeper.join(joining(code), now).expect("joined");
        let mut line = keeper
            .admit(&proof(&joined), PROTOCOL, fingerprint())
            .expect("let in");
        assert!(matches!(line.0.has_changed(), Ok(false)), "not cut yet");
        let lines: Vec<u32> = keeper
            .list()
            .expect("the devices")
            .iter()
            .map(|device| device.lines)
            .collect();
        assert_eq!(lines, [1]);

        keeper.forget(joined.device).expect("forgotten");
        // Its sender gone: the line is to be cut.
        assert!(line.0.has_changed().is_err());
        line.forgotten().await;
        assert!(
            keeper
                .admit(&proof(&joined), PROTOCOL, fingerprint())
                .is_none()
        );
        assert_eq!(keeper.list(), Ok(Vec::new()));
        let again = Keeper::load(scratch.devices(), true);
        assert_eq!(again.list(), Ok(Vec::new()), "forgotten on disk too");
    }

    #[test]
    fn devices_are_known_again_as_edualcd_starts() {
        let scratch = Scratch::new("again");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        let joined = keeper.join(joining(code), now).expect("joined");

        let mut again = Keeper::load(scratch.devices(), true);
        assert!(
            again
                .admit(&proof(&joined), PROTOCOL, fingerprint())
                .is_some()
        );
        let code = invited(&mut again, now);
        let next = again.join(joining(code), now).expect("joined");
        assert!(next.device > joined.device, "an id isn't given twice");
    }

    #[test]
    fn a_forgotten_devices_id_isnt_given_again() {
        let scratch = Scratch::new("ids");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        let forgotten = keeper.join(joining(code), now).expect("joined");
        keeper.forget(forgotten.device).expect("forgotten");
        let code = invited(&mut keeper, now);
        let next = keeper.join(joining(code), now).expect("joined");
        assert!(next.device > forgotten.device);
    }

    #[test]
    fn no_code_is_made_where_no_device_can_reach_edualcd() {
        let scratch = Scratch::new("not-serving");
        let mut keeper = Keeper::load(scratch.devices(), false);
        assert_eq!(
            keeper.invite(Instant::now()),
            Err(DevicesRefused::NotServing)
        );
    }

    #[test]
    fn devices_that_dont_read_let_none_in() {
        let scratch = Scratch::new("unreadable");
        std::fs::write(scratch.devices(), "not json").expect("written");
        let mut keeper = Keeper::load(scratch.devices(), true);
        assert!(matches!(
            keeper.invite(Instant::now()),
            Err(DevicesRefused::Unkept(_))
        ));
        assert!(matches!(keeper.list(), Err(DevicesRefused::Unkept(_))));
        let someone = Joined {
            device: DeviceId::default().next(),
            token: Token::new("a token".to_owned()),
        };
        assert!(
            keeper
                .admit(&proof(&someone), PROTOCOL, fingerprint())
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_devices_file_is_the_users_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new("mode");
        let mut keeper = Keeper::load(scratch.devices(), true);
        let now = Instant::now();
        let code = invited(&mut keeper, now);
        keeper.join(joining(code), now).expect("joined");
        let mode = std::fs::metadata(scratch.devices())
            .expect("kept")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
