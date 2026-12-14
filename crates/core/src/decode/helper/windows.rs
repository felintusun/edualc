//! The image decoder helper on Windows: started in an AppContainer with no capability, with a
//! restricted token at low integrity, in a job, unable to start a program or make code, as
//! Chromium's sandbox starts its processes.

#![expect(
    unsafe_code,
    reason = "a token, a job and a process started with them are Windows' API alone"
)]

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::os::windows::process::ExitStatusExt as _;
use std::path::Path;
use std::process::ExitStatus;

use windows_sys::Win32::Foundation::{
    GENERIC_ALL, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_ABANDONED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, CreateRestrictedToken,
    CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, EqualSid, FreeSid, GetLengthSid,
    GetTokenInformation, InitializeAcl, IsTokenRestricted, PSID, SECURITY_CAPABILITIES,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ACCESS_MASK,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenDefaultDacl,
    TokenGroups, TokenIntegrityLevel, TokenIsAppContainer, TokenUser, WELL_KNOWN_SID_TYPE,
    WinBuiltinUsersSid, WinLocalSystemSid, WinLowLabelSid, WinRestrictedCodeSid,
    WinUntrustedLabelSid, WinWorldSid,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemServices::{
    JOB_OBJECT_UILIMIT_ALL, PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY,
    PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY_0, PROCESS_MITIGATION_DYNAMIC_CODE_POLICY,
    PROCESS_MITIGATION_DYNAMIC_CODE_POLICY_0, PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY,
    PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY_0, PROCESS_MITIGATION_IMAGE_LOAD_POLICY,
    PROCESS_MITIGATION_IMAGE_LOAD_POLICY_0, PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY,
    PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY_0, SE_GROUP_INTEGRITY, SE_GROUP_LOGON_ID,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateMutexW, CreateProcessAsUserW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    PROCESS_INFORMATION, PROCESS_MITIGATION_POLICY, ProcessDynamicCodePolicy,
    ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy, ProcessSignaturePolicy,
    ProcessStrictHandleCheckPolicy, ReleaseMutex, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, SetProcessMitigationPolicy, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

use super::{Error, Job, PATIENCE};

/// The AppContainer the helper runs in, whose profile Windows keeps for you once it is made.
const APP_CONTAINER: &str = "edualc.ImageDecoder";
/// The AppContainer's name and description, as Windows shows them.
const APP_CONTAINER_SHOWN: &str = "edualc's image decoder";
/// HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS).
const PROFILE_EXISTS: i32 = 0x8007_00B7_u32.cast_signed();
/// The mutex held while the AppContainer's profile is made, in your logon session's namespace.
const PROFILE_MUTEX: &str = r"Local\edualc.ImageDecoder.profile";

/// What the helper may commit: decoding's allocations and the program around them, as its
/// address space is bounded on Linux.
const MAX_COMMIT_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum ConfineError {
    #[error("{0}")]
    System(#[from] std::io::Error),
    #[error("the helper wasn't started in its sandbox")]
    Unconfined,
}

/// Starts the helper for `job` confined, hands it `bytes`, and returns its answer, cut a byte
/// past `max_answer_bytes`. Dropped before it is done, it kills the helper.
pub(super) async fn talk(
    job: Job,
    bytes: &[u8],
    max_answer_bytes: usize,
) -> Result<Vec<u8>, Error> {
    let program = std::env::current_exe().map_err(Error::Start)?;
    let launch = Launch {
        program: &program,
        arguments: vec![job.as_ref().into()],
        environment: helper_environment(),
    };
    let helper = Confined::start(&launch).map_err(Error::Start)?;
    helper.talk(bytes.to_vec(), max_answer_bytes).await
}

/// Refuses to go on unless the helper was started confined, in an AppContainer with a
/// restricted token at low integrity or below; then takes away the means to run new code. Each
/// policy's `Flags` holds its fields as Microsoft's documentation of the structure lists them,
/// the first in bit 0.
pub(super) fn confine() -> Result<(), ConfineError> {
    let token = own_token(TOKEN_QUERY)?;
    // SAFETY: `token` is open for querying.
    if unsafe { IsTokenRestricted(token.as_raw_handle()) } == 0 {
        return Err(ConfineError::Unconfined);
    }
    // TokenIsAppContainer is a DWORD, nonzero in one.
    let contained = information(token.as_raw_handle(), TokenIsAppContainer)?;
    if contained
        .first()
        .is_none_or(|word| *word & u64::from(u32::MAX) == 0)
    {
        return Err(ConfineError::Unconfined);
    }
    let label = information(token.as_raw_handle(), TokenIntegrityLevel)?;
    // SAFETY: `information` holds what Windows wrote for TokenIntegrityLevel, a
    // TOKEN_MANDATORY_LABEL followed by the SID it points to, aligned for both.
    let level = unsafe { (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
    let low = Sid::well_known(WinLowLabelSid)?;
    let untrusted = Sid::well_known(WinUntrustedLabelSid)?;
    if !low.is(level) && !untrusted.is(level) {
        return Err(ConfineError::Unconfined);
    }
    // ProhibitDynamicCode: no memory is made executable.
    mitigate(
        ProcessDynamicCodePolicy,
        &PROCESS_MITIGATION_DYNAMIC_CODE_POLICY {
            Anonymous: PROCESS_MITIGATION_DYNAMIC_CODE_POLICY_0 { Flags: 1 },
        },
    )?;
    // MicrosoftSignedOnly: no library loads but Windows' own.
    mitigate(
        ProcessSignaturePolicy,
        &PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY {
            Anonymous: PROCESS_MITIGATION_BINARY_SIGNATURE_POLICY_0 { Flags: 1 },
        },
    )?;
    // NoRemoteImages, NoLowMandatoryLabelImages, PreferSystem32Images.
    mitigate(
        ProcessImageLoadPolicy,
        &PROCESS_MITIGATION_IMAGE_LOAD_POLICY {
            Anonymous: PROCESS_MITIGATION_IMAGE_LOAD_POLICY_0 { Flags: 0b111 },
        },
    )?;
    // DisableExtensionPoints: no AppInit DLLs, hooks or IMEs loaded into it.
    mitigate(
        ProcessExtensionPointDisablePolicy,
        &PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY {
            Anonymous: PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY_0 { Flags: 1 },
        },
    )?;
    // RaiseExceptionOnInvalidHandleReference, HandleExceptionsPermanentlyEnabled: a forged
    // handle ends it (the job kills a process an exception would end).
    mitigate(
        ProcessStrictHandleCheckPolicy,
        &PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY {
            Anonymous: PROCESS_MITIGATION_STRICT_HANDLE_CHECK_POLICY_0 { Flags: 0b11 },
        },
    )?;
    Ok(())
}

/// Sets this process's mitigation `kind` to `policy`, the structure `kind` takes; once set,
/// none can be turned off again.
fn mitigate<Policy>(kind: PROCESS_MITIGATION_POLICY, policy: &Policy) -> std::io::Result<()> {
    // SAFETY: `policy` is the structure `kind` asks for, of the size given.
    let set = unsafe {
        SetProcessMitigationPolicy(kind, std::ptr::from_ref(policy).cast(), size_of::<Policy>())
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The helper's only environment: `SystemRoot`, without which parts of Windows don't load, and
/// `LOCALAPPDATA`, without which Windows starts no process in an AppContainer
/// (ERROR_ENVVAR_NOT_FOUND).
fn helper_environment() -> Vec<(OsString, OsString)> {
    ["SystemRoot", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name.into(), value)))
        .collect()
}

/// A program to start confined: its arguments, and the only environment it gets.
#[derive(Debug)]
struct Launch<'program> {
    program: &'program Path,
    arguments: Vec<OsString>,
    environment: Vec<(OsString, OsString)>,
}

/// A helper started confined, and our ends of its standard input and output.
#[derive(Debug)]
struct Confined {
    /// The helper's job, which ends it as this last handle to it closes.
    job: OwnedHandle,
    process: OwnedHandle,
    input: File,
    output: File,
}

impl Confined {
    /// Starts `launch` in the helper's AppContainer with a restricted token at low integrity,
    /// suspended until it is in a job of its own, holding no handle but its standard input and
    /// output. Windows opens `launch.program` as we can, so it may be in a folder of yours. The
    /// first time, the AppContainer's profile is made.
    fn start(launch: &Launch<'_>) -> std::io::Result<Self> {
        let container = AppContainer::decoder()?;
        match Self::start_in(launch, &container) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                AppContainer::make_profile()?;
                Self::start_in(launch, &container)
            }
            started => started,
        }
    }

    fn start_in(launch: &Launch<'_>, container: &AppContainer) -> std::io::Result<Self> {
        let token = restricted_token(container)?;
        let job = job()?;
        let application = wide(launch.program.as_os_str());
        let mut line = command_line(launch);
        let environment = environment_block(&launch.environment);
        let directory = std::env::var_os("SystemRoot").map(|root| wide(&root));
        let (child_input, input) = pipe()?;
        let (output, child_output) = pipe()?;
        let inherited = [child_input.as_raw_handle(), child_output.as_raw_handle()];
        // No capability: no network, loopback too, and nothing of yours.
        let capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: container.as_psid(),
            Capabilities: std::ptr::null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        };
        // No child process, past the job's limit of one process: a console's host is one, so the
        // helper starts detached, with none.
        let child_policy = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
        let mut attributes = Attributes::new(3)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &child_policy)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb =
            u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(std::io::Error::other)?;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = child_input.as_raw_handle();
        startup.StartupInfo.hStdOutput = child_output.as_raw_handle();
        startup.lpAttributeList = attributes.as_mut_ptr();
        // The handle list passes only inheritable handles on. They are made so as late as can
        // be: a process another thread starts meanwhile, inheriting all, would hold them too,
        // and the helper's output would end only once both had.
        inheritable(&child_input)?;
        inheritable(&child_output)?;
        let mut started = PROCESS_INFORMATION::default();
        // SAFETY: the strings are NUL-terminated and the environment double-NUL-terminated
        // UTF-16, as CREATE_UNICODE_ENVIRONMENT says; `line` is writable, as CreateProcessW
        // wants. The attribute list and the values it points to live past the call.
        let created = unsafe {
            CreateProcessAsUserW(
                token.as_raw_handle(),
                application.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_SUSPENDED
                    | DETACHED_PROCESS
                    | CREATE_UNICODE_ENVIRONMENT
                    | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                directory.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
                &raw const startup.StartupInfo,
                &raw mut started,
            )
        };
        if created == 0 {
            return Err(std::io::Error::last_os_error());
        }
        drop((child_input, child_output, attributes));
        // SAFETY: CreateProcessAsUserW opened both handles for us, and nothing else owns them.
        let (process, thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(started.hProcess),
                OwnedHandle::from_raw_handle(started.hThread),
            )
        };
        if let Err(error) = into_job(&job, &process, &thread) {
            // SAFETY: `process` is open with all access, as CreateProcessAsUserW gives it.
            if unsafe { TerminateProcess(process.as_raw_handle(), 1) } == 0 {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "couldn't end an image decoder that wasn't confined"
                );
            }
            return Err(error);
        }
        Ok(Self {
            job,
            process,
            input: File::from(input),
            output: File::from(output),
        })
    }

    /// Hands the helper `bytes` and returns its answer, cut a byte past `max_answer_bytes`.
    /// Anonymous pipes can't be waited on asynchronously, so threads of tokio's block on them.
    async fn talk(self, bytes: Vec<u8>, max_answer_bytes: usize) -> Result<Vec<u8>, Error> {
        let Self {
            job,
            process,
            mut input,
            output,
        } = self;
        // Its end of input comes as the thread drops `input`: the helper reads to it.
        let handing = tokio::task::spawn_blocking(move || input.write_all(&bytes));
        let limit = u64::try_from(max_answer_bytes + 1).unwrap_or(u64::MAX);
        let reading = tokio::task::spawn_blocking(move || {
            let mut answer = Vec::new();
            output
                .take(limit)
                .read_to_end(&mut answer)
                .map(|_count| answer)
        });
        let ending = tokio::task::spawn_blocking(move || exit_status(&process));
        // We hold the job across the waits: dropped early, it ends the helper, which ends them.
        let (handed, answer, status) = tokio::join!(handing, reading, ending);
        drop(job);
        let status = status.map_err(Error::Pipes)?.map_err(Error::Read)?;
        if !status.success() {
            return Err(Error::Failed(status));
        }
        handed.map_err(Error::Pipes)?.map_err(Error::Hand)?;
        answer.map_err(Error::Pipes)?.map_err(Error::Read)
    }
}

/// Puts the suspended helper in `job` and lets it run.
fn into_job(job: &OwnedHandle, process: &OwnedHandle, thread: &OwnedHandle) -> std::io::Result<()> {
    // SAFETY: both handles are open, the process's with all access.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `thread` is the helper's first thread, open with all access.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Waits for the helper to end and returns how it ended.
fn exit_status(process: &OwnedHandle) -> std::io::Result<ExitStatus> {
    // SAFETY: `process` is open with all access, SYNCHRONIZE among it.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut code = 0;
    // SAFETY: `process` is open with all access, and Windows writes one u32 to `code`.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(ExitStatus::from_raw(code))
}

/// Makes a job that holds one process at a time, and ends it once its time or memory runs out,
/// it fails, or the job's last handle closes. Its processes can't reach the clipboard, other
/// processes' windows or the desktop's settings.
fn job() -> std::io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name are asked for.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW opened it for us, and nothing else owns it.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_PROCESS_TIME
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    // In 100 ns ticks.
    limits.BasicLimitInformation.PerProcessUserTimeLimit =
        i64::try_from(PATIENCE.as_nanos() / 100).map_err(std::io::Error::other)?;
    limits.ProcessMemoryLimit = MAX_COMMIT_BYTES;
    set_job(&job, JobObjectExtendedLimitInformation, &limits)?;
    let restrictions = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_ALL,
    };
    set_job(&job, JobObjectBasicUIRestrictions, &restrictions)?;
    Ok(job)
}

fn set_job<Information>(
    job: &OwnedHandle,
    class: windows_sys::Win32::System::JobObjects::JOBOBJECTINFOCLASS,
    information: &Information,
) -> std::io::Result<()> {
    let size = u32::try_from(size_of::<Information>()).map_err(std::io::Error::other)?;
    // SAFETY: `information` is the structure `class` asks for, of the size given.
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            class,
            std::ptr::from_ref(information).cast(),
            size,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Makes a restricted version of this process's token, at low integrity and with no privilege.
/// The user and every group but Everyone, Users and the logon session only deny; what is
/// opened must also be open to Everyone, Users, the logon session or restricted code. So the
/// helper reaches System32 to load, its own logon session's desktop, and no file of yours.
fn restricted_token(container: &AppContainer) -> std::io::Result<OwnedHandle> {
    // The restricted token's handle has this handle's access: TOKEN_ADJUST_DEFAULT is for its
    // integrity level.
    let own =
        own_token(TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT)?;
    let user = information(own.as_raw_handle(), TokenUser)?;
    let groups = information(own.as_raw_handle(), TokenGroups)?;
    // SAFETY: `information` holds what Windows wrote for TokenUser, a TOKEN_USER and the SID
    // it points to, aligned for both.
    let user = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    // SAFETY: as for the user, a TOKEN_GROUPS whose `Groups` runs on for `GroupCount` entries.
    let groups = unsafe {
        let groups = &*groups.as_ptr().cast::<TOKEN_GROUPS>();
        std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize)
    };
    let everyone = Sid::well_known(WinWorldSid)?;
    let users = Sid::well_known(WinBuiltinUsersSid)?;
    let restricted = Sid::well_known(WinRestrictedCodeSid)?;
    let logon_session = groups
        .iter()
        .find(|group| group.Attributes & SE_GROUP_LOGON_ID.cast_unsigned() != 0)
        .map(|group| group.Sid);
    let kept = |sid: PSID| {
        everyone.is(sid)
            || users.is(sid)
            || logon_session.is_some_and(|logon| {
                // SAFETY: both point into `groups`' buffer, alive here.
                unsafe { EqualSid(logon, sid) != 0 }
            })
    };
    let only_deny: Vec<SID_AND_ATTRIBUTES> = std::iter::once(user)
        .chain(
            groups
                .iter()
                // An integrity level isn't a group to deny: the token's is set below.
                .filter(|group| group.Attributes & SE_GROUP_INTEGRITY.cast_unsigned() == 0)
                .map(|group| group.Sid)
                .filter(|sid| !kept(*sid)),
        )
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: 0,
        })
        .collect();
    let restricting: Vec<SID_AND_ATTRIBUTES> =
        [everyone.as_psid(), users.as_psid(), restricted.as_psid()]
            .into_iter()
            .chain(logon_session)
            .map(|sid| SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0,
            })
            .collect();
    let count =
        |sids: &[SID_AND_ATTRIBUTES]| u32::try_from(sids.len()).map_err(std::io::Error::other);
    let mut token = std::ptr::null_mut();
    // SAFETY: both lists point to SIDs alive across the call: `groups`' and `user`'s buffers,
    // and the well-known SIDs above. Windows writes one handle to `token`.
    let made = unsafe {
        CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            count(&only_deny)?,
            only_deny.as_ptr(),
            0,
            std::ptr::null(),
            count(&restricting)?,
            restricting.as_ptr(),
            &raw mut token,
        )
    };
    if made == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreateRestrictedToken opened it for us, and nothing else owns it.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // What the helper makes as it starts, it must open again: a default DACL for the user
    // alone, whom the token only denies, would end it before `main` (STATUS_DLL_INIT_FAILED).
    let system = Sid::well_known(WinLocalSystemSid)?;
    let owners: Vec<PSID> = [
        system.as_psid(),
        user,
        restricted.as_psid(),
        container.as_psid(),
    ]
    .into_iter()
    .chain(logon_session)
    .collect();
    set_default_dacl(&token, &owners)?;
    set_integrity(&token, WinLowLabelSid)?;
    Ok(token)
}

/// Sets the DACL what `token`'s process makes gets: all access for each of `sids`.
fn set_default_dacl(token: &OwnedHandle, sids: &[PSID]) -> std::io::Result<()> {
    let ace_bytes = |sid: PSID| {
        // SAFETY: each of `sids` is a whole SID, alive across the call.
        let sid_bytes = unsafe { GetLengthSid(sid) } as usize;
        // ACCESS_ALLOWED_ACE ends in the SID's first u32.
        size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_bytes
    };
    let bytes = size_of::<ACL>() + sids.iter().map(|sid| ace_bytes(*sid)).sum::<usize>();
    let bytes_u32 = u32::try_from(bytes).map_err(std::io::Error::other)?;
    // u32s align it for the ACL's header and its ACEs.
    let mut acl = vec![0u32; bytes.div_ceil(size_of::<u32>())];
    // SAFETY: `acl` holds `bytes` bytes, as said.
    if unsafe { InitializeAcl(acl.as_mut_ptr().cast(), bytes_u32, ACL_REVISION) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    for sid in sids {
        // SAFETY: the ACL was made with room for this ACE; `sid` is whole and alive.
        if unsafe { AddAccessAllowedAce(acl.as_mut_ptr().cast(), ACL_REVISION, GENERIC_ALL, *sid) }
            == 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    let default = TOKEN_DEFAULT_DACL {
        DefaultDacl: acl.as_mut_ptr().cast(),
    };
    let size = u32::try_from(size_of::<TOKEN_DEFAULT_DACL>()).map_err(std::io::Error::other)?;
    // SAFETY: `default` points to `acl`, both alive across the call; Windows copies the ACL.
    let set = unsafe {
        SetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            (&raw const default).cast(),
            size,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn own_token(access: TOKEN_ACCESS_MASK) -> std::io::Result<OwnedHandle> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the pseudo-handle is this process's; Windows writes one handle to `token`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), access, &raw mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken opened it for us, and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Sets `token`'s integrity level to the one `label` names.
fn set_integrity(token: &OwnedHandle, label: WELL_KNOWN_SID_TYPE) -> std::io::Result<()> {
    let label = Sid::well_known(label)?;
    let mandatory = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: label.as_psid(),
            Attributes: SE_GROUP_INTEGRITY.cast_unsigned(),
        },
    };
    // SAFETY: `label` is a whole SID.
    let sid_bytes = unsafe { GetLengthSid(label.as_psid()) };
    let size = u32::try_from(size_of::<TOKEN_MANDATORY_LABEL>()).map_err(std::io::Error::other)?
        + sid_bytes;
    // SAFETY: `mandatory` points to `label`, both alive across the call.
    let set = unsafe {
        SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const mandatory).cast(),
            size,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Returns what `token` holds of `class`, in a buffer aligned for the pointers it holds.
fn information(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> std::io::Result<Vec<u64>> {
    let mut bytes = 0;
    // SAFETY: asked with no buffer, Windows only writes the size it needs to `bytes`.
    let sized =
        unsafe { GetTokenInformation(token, class, std::ptr::null_mut(), 0, &raw mut bytes) };
    if sized == 0 && bytes == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buffer` holds at least `bytes` bytes.
    let got = unsafe {
        GetTokenInformation(
            token,
            class,
            buffer.as_mut_ptr().cast(),
            bytes,
            &raw mut bytes,
        )
    };
    if got == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(buffer)
}

/// The helper's AppContainer SID, which Windows allocated.
struct AppContainer(PSID);

impl AppContainer {
    /// Makes the helper's AppContainer profile, which Windows starts no process in the
    /// AppContainer without (ERROR_FILE_NOT_FOUND), and keeps.
    ///
    /// Made by two at once, as the window and edualcd or two decodes may, it fails for one
    /// (E_UNEXPECTED or ERROR_BAD_ENVIRONMENT) and is half made for the other's start. A mutex
    /// of your logon session's lets one make it while the others wait, then find it made.
    fn make_profile() -> std::io::Result<()> {
        let making = wide(OsStr::new(PROFILE_MUTEX));
        // SAFETY: `making` is NUL-terminated UTF-16; no attributes are asked for.
        let raw = unsafe { CreateMutexW(std::ptr::null(), 0, making.as_ptr()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: CreateMutexW opened it for us, and nothing else owns this handle.
        let mutex = unsafe { OwnedHandle::from_raw_handle(raw) };
        let patience = u32::try_from(PATIENCE.as_millis()).map_err(std::io::Error::other)?;
        // SAFETY: `mutex` is open with all access, SYNCHRONIZE among it.
        match unsafe { WaitForSingleObject(mutex.as_raw_handle(), patience) } {
            // An owner that ended holding it left nothing to undo: the profile is made whole or
            // not at all, and made again then.
            WAIT_OBJECT_0 | WAIT_ABANDONED => {}
            WAIT_TIMEOUT => return Err(std::io::ErrorKind::TimedOut.into()),
            _failed => return Err(std::io::Error::last_os_error()),
        }
        let name = wide(OsStr::new(APP_CONTAINER));
        let shown = wide(OsStr::new(APP_CONTAINER_SHOWN));
        let mut sid = std::ptr::null_mut();
        // SAFETY: the strings are NUL-terminated UTF-16; no capability is given; Windows writes
        // one SID to `sid`.
        let made = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                shown.as_ptr(),
                shown.as_ptr(),
                std::ptr::null(),
                0,
                &raw mut sid,
            )
        };
        // SAFETY: we hold `mutex`, as waited for above.
        let released = unsafe { ReleaseMutex(mutex.as_raw_handle()) };
        let release_error = (released == 0).then(std::io::Error::last_os_error);
        match made {
            0.. => drop(Self(sid)),
            PROFILE_EXISTS => {}
            failed => return Err(std::io::Error::from_raw_os_error(failed)),
        }
        release_error.map_or(Ok(()), Err)
    }

    /// Returns the helper's AppContainer SID, which follows from its name.
    fn decoder() -> std::io::Result<Self> {
        let name = wide(OsStr::new(APP_CONTAINER));
        let mut sid = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated UTF-16; Windows writes one SID to `sid`.
        let derived =
            unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &raw mut sid) };
        if derived < 0 {
            return Err(std::io::Error::from_raw_os_error(derived));
        }
        Ok(Self(sid))
    }

    /// The SID as Windows' functions take it; they don't write to it.
    fn as_psid(&self) -> PSID {
        self.0
    }
}

impl Drop for AppContainer {
    fn drop(&mut self) {
        // SAFETY: CreateAppContainerProfile or DeriveAppContainerSidFromAppContainerName
        // allocated it, which both say to free with FreeSid, once.
        unsafe { FreeSid(self.0) };
    }
}

/// A well-known SID, such as Everyone's.
struct Sid([u32; SECURITY_MAX_SID_SIZE as usize / 4]);

impl Sid {
    fn well_known(kind: WELL_KNOWN_SID_TYPE) -> std::io::Result<Self> {
        let mut sid = Self([0; SECURITY_MAX_SID_SIZE as usize / 4]);
        let mut bytes = SECURITY_MAX_SID_SIZE;
        // SAFETY: `sid` holds SECURITY_MAX_SID_SIZE bytes, as `bytes` says; none of the kinds
        // used needs a domain.
        let made = unsafe {
            CreateWellKnownSid(
                kind,
                std::ptr::null_mut(),
                sid.0.as_mut_ptr().cast(),
                &raw mut bytes,
            )
        };
        if made == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(sid)
    }

    /// The SID as Windows' functions take it; they don't write to it.
    fn as_psid(&self) -> PSID {
        self.0.as_ptr().cast_mut().cast()
    }

    fn is(&self, other: PSID) -> bool {
        // SAFETY: both are whole SIDs; the caller's lives across the call.
        unsafe { EqualSid(self.as_psid(), other) != 0 }
    }
}

/// The attributes a process starts with, pointing to values that live as long as `'values`.
struct Attributes<'values> {
    /// PROC_THREAD_ATTRIBUTE_LIST is opaque; u64s align it for the pointers it holds.
    buffer: Vec<u64>,
    values: PhantomData<&'values ()>,
}

impl<'values> Attributes<'values> {
    fn new(count: u32) -> std::io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: asked with no list, Windows only writes the size it needs to `bytes`.
        let sized = unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &raw mut bytes)
        };
        if sized == 0 && bytes == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; bytes.div_ceil(size_of::<u64>())];
        // SAFETY: `buffer` holds at least `bytes` bytes.
        let made = unsafe {
            InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), count, 0, &raw mut bytes)
        };
        if made == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            buffer,
            values: PhantomData,
        })
    }

    fn set<Value>(&mut self, attribute: u32, value: &'values Value) -> std::io::Result<()> {
        // SAFETY: the list was initialized for this many attributes, and `value` outlives it,
        // as `'values` says.
        let set = unsafe {
            UpdateProcThreadAttribute(
                self.as_mut_ptr(),
                0,
                attribute as usize,
                std::ptr::from_ref(value).cast(),
                size_of::<Value>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.buffer.as_mut_ptr().cast()
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: the list was initialized in `new`, and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

/// Makes a pipe whose ends nothing inherits yet: (read, write).
fn pipe() -> std::io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: Windows writes one handle to each; no attributes are given.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, std::ptr::null(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreatePipe opened both for us, and nothing else owns them.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn inheritable(handle: &OwnedHandle) -> std::io::Result<()> {
    // SAFETY: `handle` is open.
    let set = unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Returns `text` as UTF-16, NUL-terminated.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Returns the program and its arguments as one line, each quoted so that the C runtime and
/// Rust's `std::env::args` split it back as they were, NUL-terminated.
fn command_line(launch: &Launch<'_>) -> Vec<u16> {
    let mut line = Vec::new();
    let words = std::iter::once(launch.program.as_os_str())
        .chain(launch.arguments.iter().map(OsString::as_os_str));
    for (index, word) in words.enumerate() {
        if index > 0 {
            line.push(u16::from(b' '));
        }
        quote(word, &mut line);
    }
    line.push(0);
    line
}

/// Appends `word` in quotes. Backslashes count only before a quote: there, and before the
/// closing quote, they are doubled, and a quote within is escaped by one more.
fn quote(word: &OsStr, line: &mut Vec<u16>) {
    let (backslash, quote) = (u16::from(b'\\'), u16::from(b'"'));
    line.push(quote);
    let mut backslashes = 0;
    for unit in word.encode_wide() {
        if unit == backslash {
            backslashes += 1;
            continue;
        }
        let escaped = if unit == quote {
            backslashes * 2 + 1
        } else {
            backslashes
        };
        line.extend(std::iter::repeat_n(backslash, escaped));
        line.push(unit);
        backslashes = 0;
    }
    line.extend(std::iter::repeat_n(backslash, backslashes * 2));
    line.push(quote);
}

/// Returns `variables` as an environment block: `NAME=value` each, NUL-terminated, sorted by
/// name regardless of case as Windows keeps them, and a NUL after the last.
fn environment_block(variables: &[(OsString, OsString)]) -> Vec<u16> {
    let mut sorted: Vec<&(OsString, OsString)> = variables.iter().collect();
    sorted.sort_by_key(|(name, _value)| name.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (name, value) in sorted {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    /// Set in a test's own process started confined: which test's part to play.
    const CHILD: &str = "EDUALC_CONFINED_CHILD";
    /// Where the confined test looks for what it shouldn't reach.
    const HOME: &str = "EDUALC_HOME";
    const SCRATCH: &str = "EDUALC_SCRATCH";
    /// A loopback address the test listens at, which the helper shouldn't reach.
    const LISTENING: &str = "EDUALC_LISTENING";

    /// This test binary, `program`, started to run `test` alone, with `role` and `more` as its
    /// environment.
    fn this_test<'program>(
        program: &'program Path,
        test: &str,
        role: &str,
        more: &[(&str, &Path)],
    ) -> Launch<'program> {
        let mut environment = helper_environment();
        environment.push((CHILD.into(), role.into()));
        environment.extend(
            more.iter()
                .map(|(name, path)| ((*name).into(), path.into())),
        );
        Launch {
            program,
            arguments: ["--exact", test, "--test-threads=1"]
                .into_iter()
                .map(OsString::from)
                .collect(),
            environment,
        }
    }

    /// Runs `launch` confined, handing it `input`, and returns its exit code.
    async fn run_confined(launch: &Launch<'_>, input: Vec<u8>) -> Option<i32> {
        let confined = Confined::start(launch).expect("starts confined");
        match confined.talk(input, 1024 * 1024).await {
            Ok(_output) => Some(0),
            Err(Error::Failed(status)) => status.code(),
            Err(error) => panic!("{error}"),
        }
    }

    /// Whether a connection to `listening` is taken. Refused, one waits out Windows' timeout of
    /// about 20 s; taken, it takes no time on loopback.
    fn reaches(listening: &str) -> bool {
        listening.parse().is_ok_and(|address| {
            std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_ok()
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_confined_helper_reaches_no_file_of_yours_no_network_and_no_program() {
        const TEST: &str = "decode::helper::windows::tests::a_confined_helper_reaches_no_file_of_yours_no_network_and_no_program";
        if std::env::var_os(CHILD).is_some() {
            if let Err(error) = confine() {
                eprintln!("{error}");
                std::process::exit(3);
            }
            let home = std::env::var_os(HOME).expect("a home to look at");
            let scratch = PathBuf::from(std::env::var_os(SCRATCH).expect("a scratch folder"));
            let system32 =
                PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32");
            let listening = std::env::var(LISTENING).expect("an address to try");
            let reached = [
                std::fs::read_dir(&home).is_ok(),
                std::fs::write(scratch.join("written"), b"reached").is_ok(),
                std::process::Command::new(system32.join("cmd.exe"))
                    .args(["/c", "exit"])
                    .status()
                    .is_ok(),
                reaches(&listening),
            ];
            std::process::exit(
                reached
                    .iter()
                    .position(|was| *was)
                    .map_or(0, |index| 10 + i32::try_from(index).expect("few")),
            );
        }
        let home = std::env::home_dir().expect("a home");
        let scratch = std::env::temp_dir().join(format!("edualc-confined-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).expect("a scratch folder");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let listening = listener.local_addr().expect("its address").to_string();
        let program = std::env::current_exe().expect("this test");
        let launch = this_test(
            &program,
            TEST,
            "reach",
            &[
                (HOME, &home),
                (SCRATCH, &scratch),
                (LISTENING, Path::new(&listening)),
            ],
        );
        assert!(std::fs::read_dir(&home).is_ok(), "we reach it ourselves");
        assert!(reaches(&listening), "we reach it ourselves");
        // 10: read your home; 11: wrote a file of yours; 12: started a program; 13: reached
        // the network.
        assert_eq!(run_confined(&launch, Vec::new()).await, Some(0), "confined");
        assert!(!scratch.join("written").exists());
        let unconfined = std::process::Command::new(&program)
            .args(&launch.arguments)
            .envs(launch.environment.iter().map(|(name, value)| (name, value)))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("ran");
        assert_eq!(unconfined.code(), Some(3), "started without the sandbox");
        std::fs::remove_dir_all(&scratch).expect("the scratch folder goes");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_confined_helper_decodes_what_it_is_handed() {
        const TEST: &str =
            "decode::helper::windows::tests::a_confined_helper_decodes_what_it_is_handed";
        if std::env::var_os(CHILD).is_some() {
            if confine().is_err() {
                std::process::exit(3);
            }
            let mut bytes = Vec::new();
            if std::io::stdin().read_to_end(&mut bytes).is_err() {
                std::process::exit(4);
            }
            let decoded = super::super::decoded(&bytes, super::super::MAX_SIDE_PX);
            let fits =
                decoded.is_ok_and(|picture| (picture.width_px, picture.height_px) == (300, 200));
            std::process::exit(if fits { 0 } else { 5 });
        }
        let image = image::RgbaImage::from_pixel(300, 200, image::Rgba([10, 20, 30, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encodes");
        let program = std::env::current_exe().expect("this test");
        let launch = this_test(&program, TEST, "decode", &[]);
        assert_eq!(run_confined(&launch, png.into_inner()).await, Some(0));
    }

    #[test]
    fn this_process_is_not_confined() {
        assert!(matches!(confine(), Err(ConfineError::Unconfined)));
    }

    #[test]
    fn arguments_are_quoted_as_the_c_runtime_splits_them() {
        // Microsoft's "Parsing C command-line arguments": backslashes are literal unless they
        // precede a quote; 2n of them before one become n and end the argument's quoting,
        // 2n + 1 become n and a literal quote.
        let quoted = |word: &str| {
            let mut line = Vec::new();
            quote(OsStr::new(word), &mut line);
            String::from_utf16(&line).expect("UTF-16")
        };
        assert_eq!(quoted(r"a\\\b"), r#""a\\\b""#);
        assert_eq!(quoted(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quoted(r"C:\some folder\"), r#""C:\some folder\\""#);
        assert_eq!(quoted(""), r#""""#);
    }

    #[test]
    fn the_environment_block_is_sorted_and_ends_twice() {
        let block = environment_block(&[("b".into(), "2".into()), ("A".into(), "1".into())]);
        assert_eq!(String::from_utf16(&block).expect("UTF-16"), "A=1\0b=2\0\0");
        assert_eq!(environment_block(&[]), [0, 0]);
    }
}
