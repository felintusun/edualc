//! Generators for the leaves bolero cannot make on its own: types from other crates, and
//! Warte's own values that only hold certain text.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use bolero::generator::{ValueGenerator, produce};
use web_time::{SystemTime, UNIX_EPOCH};

use crate::ids::SessionId;
use crate::ipc::{ApprovalChoice, ApprovalDecision, ApprovalDigest, CreateProjectError};
use crate::settings::ProjectMark;

/// Returns a generator of paths made from generated text.
pub(crate) fn path() -> impl ValueGenerator<Output = PathBuf> {
    produce::<String>().map_gen(PathBuf::from)
}

/// Returns a generator of lists of paths.
pub(crate) fn paths() -> impl ValueGenerator<Output = Vec<PathBuf>> {
    produce::<Vec<String>>().map_gen(|paths| paths.into_iter().map(PathBuf::from).collect())
}

/// Returns a generator of paths that may be left out.
pub(crate) fn optional_path() -> impl ValueGenerator<Output = Option<PathBuf>> {
    produce::<Option<String>>().map_gen(|path| path.map(PathBuf::from))
}

/// Returns a generator of times the system can hold.
pub(crate) fn system_time() -> impl ValueGenerator<Output = SystemTime> {
    produce::<u64>().map_gen(|seconds| UNIX_EPOCH + Duration::from_secs(seconds % LATEST_SECONDS))
}

/// Returns a generator of names a device may join by.
pub(crate) fn device_name() -> impl ValueGenerator<Output = String> {
    produce::<String>().map_gen(|text| {
        let body: String = text
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(crate::ipc::DeviceName::LONGEST - 1)
            .collect();
        format!("d{body}")
    })
}

/// Returns a generator of tokens and join codes.
pub(crate) fn secret() -> impl ValueGenerator<Output = secrecy::SecretString> {
    produce::<String>().map_gen(secrecy::SecretString::from)
}

/// Returns a generator of a path or the reason it wasn't read.
pub(crate) fn path_result() -> impl ValueGenerator<Output = Result<PathBuf, String>> {
    produce::<Result<String, String>>().map_gen(|result| result.map(PathBuf::from))
}

/// Returns a generator of a new project's folder or why it wasn't made.
pub(crate) fn created_result() -> impl ValueGenerator<Output = Result<PathBuf, CreateProjectError>>
{
    produce::<Result<String, CreateProjectError>>().map_gen(|result| result.map(PathBuf::from))
}

/// Returns a generator of times that may be left out.
pub(crate) fn optional_system_time() -> impl ValueGenerator<Output = Option<SystemTime>> {
    produce::<Option<u64>>().map_gen(|seconds| {
        seconds.map(|value| UNIX_EPOCH + Duration::from_secs(value % LATEST_SECONDS))
    })
}

/// The latest time generated, in seconds after 1970. Windows counts time in 100 ns from 1601
/// in 64 bits, to the year 30828; Linux goes further.
#[cfg(not(windows))]
const LATEST_SECONDS: u64 = 1 << 40;
#[cfg(windows)]
const LATEST_SECONDS: u64 = 1 << 34;

/// Returns a generator of uuids.
pub(crate) fn uuid() -> impl ValueGenerator<Output = uuid::Uuid> {
    produce::<u128>().map_gen(uuid::Uuid::from_u128)
}

/// Returns a generator of session ids as the text the wire carries.
pub(crate) fn session_id_text() -> impl ValueGenerator<Output = String> {
    uuid().map_gen(|id| SessionId::from(id).to_string())
}

/// Returns a generator of plain task names that [`crate::external::wire::SubagentTask`] accepts.
pub(crate) fn subagent_task_text() -> impl ValueGenerator<Output = String> {
    produce::<String>().map_gen(|text| {
        let body: String = text
            .chars()
            .filter(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_'))
            .take(32)
            .collect();
        if body.is_empty() {
            "a1".to_owned()
        } else {
            body
        }
    })
}

/// Returns a generator of folder names that survive validation.
pub(crate) fn project_name_text() -> impl ValueGenerator<Output = String> {
    produce::<String>().map_gen(|text| {
        let name: String = text
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '/')
            .take(32)
            .collect();
        if matches!(name.as_str(), "" | "." | "..") {
            "app".to_owned()
        } else {
            name
        }
    })
}

/// Returns a generator of API keys that [`crate::ipc::ApiKey::parse`] accepts.
pub(crate) fn api_key_text() -> impl ValueGenerator<Output = zeroize::Zeroizing<String>> {
    produce::<String>().map_gen(|text| {
        let body: String = text
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(64)
            .collect();
        zeroize::Zeroizing::new(format!("sk-ant-{body}"))
    })
}

/// Returns a generator of the times Claude Code may leave out.
pub(crate) fn optional_timestamp() -> impl ValueGenerator<Output = Option<jiff::Timestamp>> {
    produce::<Option<i64>>().filter_map_gen(|seconds| {
        seconds
            .map(|value| jiff::Timestamp::from_second(value % 253_402_300_799))
            .transpose()
            .ok()
    })
}

/// Returns a generator of finite percentages.
pub(crate) fn float32() -> impl ValueGenerator<Output = f32> {
    produce::<f32>().map_gen(|value| if value.is_finite() { value } else { 0.0 })
}

/// Returns a generator of finite costs.
pub(crate) fn float64() -> impl ValueGenerator<Output = f64> {
    produce::<f64>().map_gen(|value| if value.is_finite() { value } else { 0.0 })
}

/// Returns a generator of the marks a window keeps on its projects.
pub(crate) fn project_marks() -> impl ValueGenerator<Output = BTreeMap<PathBuf, ProjectMark>> {
    produce::<BTreeMap<String, ProjectMark>>().map_gen(|marks| {
        marks
            .into_iter()
            .map(|(path, mark)| (PathBuf::from(path), mark))
            .collect()
    })
}

/// Returns a generator of non-blank strings for validated ids and labels.
pub(crate) fn non_empty_text() -> impl ValueGenerator<Output = String> {
    produce::<String>().map_gen(|text| {
        if text.trim().is_empty() {
            "x".to_owned()
        } else {
            text
        }
    })
}

/// Returns a generator of non-zero approval digests.
pub(crate) fn non_zero_digest() -> impl ValueGenerator<Output = ApprovalDigest> {
    produce::<[u8; 32]>().map_gen(|mut bytes| {
        if bytes == [0u8; 32] {
            bytes[0] = 1;
        }
        ApprovalDigest::from_bytes_for_test(bytes)
    })
}

/// Returns a generator of non-empty approval choice lists with non-blank labels.
pub(crate) fn approval_choices() -> impl ValueGenerator<Output = Vec<ApprovalChoice>> {
    produce::<(ApprovalDecision, String, Vec<(ApprovalDecision, String)>)>().map_gen(
        |(first_decision, first_label, rest)| {
            let label = |text: String| {
                if text.trim().is_empty() {
                    "Allow".to_owned()
                } else {
                    text
                }
            };
            let mut choices = Vec::with_capacity(1 + rest.len());
            choices.push(ApprovalChoice {
                decision: first_decision,
                label: label(first_label),
            });
            for (decision, text) in rest {
                choices.push(ApprovalChoice {
                    decision,
                    label: label(text),
                });
            }
            choices
        },
    )
}
