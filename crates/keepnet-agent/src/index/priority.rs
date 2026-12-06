//! Lowers the calling thread's CPU and I/O priority so walking a big disk
//! doesn't make the machine sluggish. Best effort: a failure is ignored.

/// Nice 19 plus idle-class I/O on Linux, background QoS (which also throttles
/// disk I/O) on macOS, background mode on Windows.
pub fn lower_current_thread() {
    imp::lower();
}

#[cfg(target_os = "linux")]
mod imp {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    const IOPRIO_CLASS_SHIFT: libc::c_long = 13;

    pub fn lower() {
        // SAFETY: plain syscalls with integer arguments. `gettid` returns the
        // calling thread's id, so only this thread is affected (on Linux,
        // `setpriority(PRIO_PROCESS, tid)` is per thread).
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid);
            if tid > 0 {
                libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 19);
            }
            // who = 0 means the calling thread.
            libc::syscall(
                libc::SYS_ioprio_set,
                IOPRIO_WHO_PROCESS,
                0 as libc::c_long,
                IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    const IOPOL_TYPE_DISK: libc::c_int = 0;
    const IOPOL_SCOPE_THREAD: libc::c_int = 2;
    const IOPOL_THROTTLE: libc::c_int = 3;

    unsafe extern "C" {
        fn setiopolicy_np(
            iotype: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }

    pub fn lower() {
        // SAFETY: both calls only change the calling thread's own scheduling.
        unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
            setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE);
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };

    pub fn lower() {
        // SAFETY: the pseudo handle of the calling thread is always valid.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod imp {
    pub fn lower() {}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn lowering_a_thread_raises_its_nice_value() {
        let nice = std::thread::spawn(|| {
            super::lower_current_thread();
            // SAFETY: reads the calling thread's own priority.
            unsafe {
                let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
                libc::getpriority(libc::PRIO_PROCESS, tid)
            }
        })
        .join()
        .unwrap();
        assert_eq!(nice, 19);
    }
}
