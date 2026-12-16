//! The devices paired with wartend, each with a token of its own.

use web_time::SystemTime;

use super::code::ShortCode;
use super::token::JoinCode;

/// wartend's id for a device paired with it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(transparent)]
pub struct DeviceId(u64);

impl DeviceId {
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }

    /// Returns the id as the line's proof covers it.
    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a device calls itself as it joins: shown where you forget it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceName(#[cfg_attr(test, generator(super::generate::device_name()))] String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "a device's name is 1 to {} characters, none of them control characters",
    DeviceName::LONGEST
)]
pub struct NotADeviceName;

impl DeviceName {
    /// The most characters a name has.
    pub const LONGEST: usize = 64;

    /// Reads a name, trimmed of spaces.
    ///
    /// # Errors
    ///
    /// Fails if nothing is left, it is longer than [`Self::LONGEST`], or it holds a control
    /// character.
    pub fn parse(text: &str) -> Result<Self, NotADeviceName> {
        let name = text.trim();
        let fits = !name.is_empty()
            && name.chars().count() <= Self::LONGEST
            && !name.chars().any(char::is_control);
        fits.then(|| Self(name.to_owned())).ok_or(NotADeviceName)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the name this machine joins wartend by: its host name, if it has one that is a
    /// device's name. Android's host name is `localhost` on every phone: a phone joins as
    /// "Android".
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn of_this_machine() -> Option<Self> {
        #[cfg(target_os = "linux")]
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
        #[cfg(any(target_os = "macos", windows))]
        let name = sysinfo::System::host_name().ok()?;
        #[cfg(target_os = "android")]
        let name = String::from("Android");
        Self::parse(&name).ok()
    }
}

impl std::fmt::Display for DeviceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for DeviceName {
    type Error = NotADeviceName;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<DeviceName> for String {
    fn from(name: DeviceName) -> Self {
        name.0
    }
}

/// How a paired device last reached wartend.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    Network,
    Bluetooth,
}

impl std::fmt::Display for TransportKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network => f.write_str("network"),
            Self::Bluetooth => f.write_str("Bluetooth"),
        }
    }
}

/// A device paired with wartend, as this machine's windows list it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: DeviceId,
    pub name: DeviceName,
    #[cfg_attr(test, generator(super::generate::system_time()))]
    pub joined: SystemTime,
    /// How it last reached wartend, if known (absent for devices paired before this was recorded).
    pub transport: Option<TransportKind>,
    /// When it last connected or paired, if known.
    #[cfg_attr(test, generator(super::generate::optional_system_time()))]
    pub last_seen: Option<SystemTime>,
    /// How many of its lines are open now.
    pub lines: u32,
}

/// The codes wartend made for a device to join with, and when it stops taking them: the join
/// code that an address carries, and the short code you type. Either is taken, once.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invited {
    pub code: JoinCode,
    #[cfg_attr(test, generator(super::code::generator()))]
    pub short: ShortCode,
    #[cfg_attr(test, generator(super::generate::system_time()))]
    pub until: SystemTime,
}

/// Why wartend didn't list, invite or forget devices.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum DevicesRefused {
    #[error("this wartend runs inside the window: no device joins it")]
    Within,
    #[error("wartend serves neither the network nor Bluetooth, so no device can join")]
    NotServing,
    #[error("wartend's keeper of devices has stopped")]
    Stopped,
    #[error("the system gave wartend no random numbers for a join code")]
    NoRandom,
    #[error("wartend makes no codes for now, after wrong ones in a row")]
    Blocked {
        #[cfg_attr(test, generator(super::generate::system_time()))]
        until: SystemTime,
    },
    #[error("couldn't keep wartend's devices: {0}")]
    Unkept(super::Unkept),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_trimmed_and_bounded() {
        assert_eq!(
            DeviceName::parse("  Pixel 8 ").map(|name| name.as_str().to_owned()),
            Ok("Pixel 8".to_owned())
        );
        assert_eq!(DeviceName::parse("   "), Err(NotADeviceName));
        assert_eq!(DeviceName::parse("a\nb"), Err(NotADeviceName));
        assert!(DeviceName::parse(&"x".repeat(DeviceName::LONGEST)).is_ok());
        assert_eq!(
            DeviceName::parse(&"x".repeat(DeviceName::LONGEST + 1)),
            Err(NotADeviceName)
        );
    }

    #[test]
    fn a_name_that_doesnt_parse_doesnt_deserialize() {
        assert!(serde_json::from_str::<DeviceName>("\"\"").is_err());
        assert!(serde_json::from_str::<DeviceName>("\"laptop\"").is_ok());
    }
}
