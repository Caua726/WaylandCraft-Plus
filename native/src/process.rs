use std::ffi::OsString;
use std::process::{Command, Stdio};

pub fn spawn(
    cmd: String,
    args: Vec<String>,
    env: Vec<(OsString, OsString)>,
) -> Result<(), ()> {
    // Capture launched-app output to a file so crashes (e.g. a game's SDL/Wayland
    // init failure) are recoverable instead of being lost to /dev/null. Steam is
    // launched through here and the game it spawns inherits these fds, so the
    // game's stdout/stderr (and crash backtrace) land in the same file.
    use std::io::Write as _;
    let open_log = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/wlc-app.log")
    };
    if let Ok(mut f) = open_log() {
        let _ = writeln!(f, "\n===== WLC spawn: {} {:?} =====", cmd, args);
    }

    let mut command = Command::new(&cmd);
    command.args(&args).stdin(Stdio::null());
    match (open_log(), open_log()) {
        (Ok(o), Ok(e)) => {
            command.stdout(Stdio::from(o)).stderr(Stdio::from(e));
        }
        _ => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }

    // Remove evil environment variables of the devil
    command
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("LD_LIBRARY_PATH");

    command.envs(env);

    // Point X11 apps at the built-in Xwayland (:42), and strip the session
    // variables that force a Wayland backend onto toolkits that can't handle
    // it (Steam's GTK2/CEF UI crashes when GDK_BACKEND/QT_QPA_PLATFORM=wayland).
    // Wayland-native apps still use WAYLAND_DISPLAY from `env` above.
    command
        .env("DISPLAY", ":42")
        .env_remove("GDK_BACKEND")
        .env_remove("QT_QPA_PLATFORM")
        .env_remove("QT_WAYLAND_DISABLE_WINDOWDECORATION")
        .env_remove("MOZ_ENABLE_WAYLAND")
        .env_remove("XDG_BACKEND")
        .env_remove("CLUTTER_BACKEND")
        .env_remove("ELECTRON_OZONE_PLATFORM_HINT");

    // Double-fork to run the executable.
    // Has to do with preventing zombie processes and such
    match unsafe { libc::fork() } {
        0 => {
            // child process
            unsafe {
                libc::setsid();
            }
            let _ = command.spawn();
            unsafe {
                libc::_exit(0);
            }
        }
        -1 => {
            // fork failed
            return Err(());
        }
        _ => { // parent process
        }
    }

    unsafe {
        libc::wait(std::ptr::null_mut());
    }

    Ok(())
}
