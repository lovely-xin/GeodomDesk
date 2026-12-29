#[cfg(any(windows, target_os = "linux"))]
use std::{
    env, io,
    process::{Command, Stdio},
};

#[cfg(any(windows, target_os = "linux"))]
fn run() -> io::Result<i32> {
    let name = if cfg!(windows) {
        "GeodomDesk.exe"
    } else {
        "geodomdesk"
    };
    let current = env::current_exe()?;
    let mut executable = current.with_file_name(name);
    if !executable.is_file() {
        executable = std::fs::canonicalize(current)?.with_file_name(name);
    }
    let mut command = Command::new(executable);
    command
        .arg("--terminal-cli")
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        // exec resets SIGPIPE before loading the companion, even if that
        // fails. Restore Rust's disposition before reporting to a closed pipe.
        const SIGPIPE: i32 = 13;
        const SIG_IGN: usize = 1;
        extern "C" {
            fn signal(signum: i32, handler: usize) -> usize;
        }
        // SAFETY: The Linux launcher is single-threaded and is about to exit.
        // SIG_IGN installs no callback. A successful exec never gets here.
        unsafe {
            signal(SIGPIPE, SIG_IGN);
        }
        Err(error)
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        let mut child = command.spawn()?;
        unsafe {
            let _ = SetConsoleCtrlHandler(None, 1);
        }
        Ok(child.wait()?.code().unwrap_or(1))
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn main() {
    use std::io::Write;
    if env::var("GEODOMDESK_CLI_SSH_ASKPASS").as_deref()==Ok("1") {
        let prompt=env::args().nth(1).unwrap_or_default().to_ascii_lowercase();
        if !prompt.contains("password")
            || prompt.contains("passphrase")
            || prompt.contains("yes/no")
            || prompt.contains("fingerprint")
        {
            std::process::exit(1);
        }
        let password=env::var("GEODOMDESK_SSH_PASSWORD").unwrap_or_default();
        if password.contains(['\r','\n']) {std::process::exit(1);}
        std::process::exit(if writeln!(io::stdout().lock(),"{password}").is_ok(){0}else{1});
    }
    #[cfg(windows)]
    if let Err(error) = own_process_tree() {
        let _ = writeln!(
            io::stderr(),
            "geodomdesk-cli: cannot manage child process lifetime: {error}"
        );
        std::process::exit(1);
    }
    std::process::exit(match run() {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(io::stderr(), "geodomdesk-cli: cannot run GeodomDesk: {error}");
            1
        }
    });
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn main() {
    eprintln!("GeodomDesk CLI requires Windows or Linux");
    std::process::exit(1);
}

#[cfg(windows)]
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

#[cfg(windows)]
fn can_inherit_process_tree(
    error: &io::Error,
    current_limits: impl FnOnce() -> Option<u32>,
) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const BREAKAWAY_FLAGS: u32 = 0x0800 | 0x1000;
    error.raw_os_error() == Some(ERROR_ACCESS_DENIED)
        && current_limits().is_some_and(|flags| {
            flags & (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | BREAKAWAY_FLAGS)
                == JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        })
}

#[cfg(windows)]
fn own_process_tree()->io::Result<()> {
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    use std::ffi::c_void;
    type Handle=*mut c_void;
    #[repr(C)] #[derive(Default)]
    struct Basic {process_time:i64,job_time:i64,flags:u32,min_working:usize,max_working:usize,active:u32,affinity:usize,priority:u32,scheduling:u32}
    #[repr(C)] #[derive(Default)]
    struct Extended {basic:Basic,io:[u64;6],process_memory:usize,job_memory:usize,peak_process:usize,peak_job:usize}
    #[link(name="kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes:*const c_void,name:*const u16)->Handle;
        fn SetInformationJobObject(job:Handle,class:i32,data:*const c_void,size:u32)->i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: i32,
            data: *mut c_void,
            size: u32,
            written: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job:Handle,process:Handle)->i32;
        fn GetCurrentProcess()->Handle;
        fn CloseHandle(handle:Handle)->i32;
    }
    unsafe {
        let job=CreateJobObjectW(std::ptr::null(),std::ptr::null());
        if job.is_null(){return Err(io::Error::last_os_error());}
        let mut limits = Extended::default();
        limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = std::mem::size_of::<Extended>() as u32;
        if SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            (&limits as *const Extended).cast(),
            size,
        ) == 0
        {
            let error = io::Error::last_os_error();
            CloseHandle(job);
            return Err(error);
        }
        if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            let error = io::Error::last_os_error();
            CloseHandle(job);
            // Windows 7 / Server 2008 R2 (pre-Win8) lacks nested jobs and inherits cleanup from the remote terminal's job.
            if can_inherit_process_tree(&error, || {
                let queried = QueryInformationJobObject(
                    std::ptr::null_mut(),
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    (&mut limits as *mut Extended).cast(),
                    size,
                    std::ptr::null_mut(),
                );
                (queried != 0).then_some(limits.basic.flags)
            }) {
                return Ok(());
            }
            return Err(error);
        }
        // The OS closes the private job handle when the launcher exits.
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn inherited_job_must_keep_and_clean_the_process_tree() {
        let denied = io::Error::from_raw_os_error(5);
        let cleanup = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        assert!(can_inherit_process_tree(&denied, || Some(cleanup)));
        assert!(!can_inherit_process_tree(&denied, || None));
        for flags in [0, cleanup | 0x0800, cleanup | 0x1000] {
            assert!(!can_inherit_process_tree(&denied, || Some(flags)));
        }
        let unexpected = io::Error::from_raw_os_error(6);
        assert!(!can_inherit_process_tree(&unexpected, || unreachable!()));
    }
}
