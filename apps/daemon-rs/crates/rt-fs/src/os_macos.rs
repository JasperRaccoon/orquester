//! What `node:os` tells of the machine, asked as libuv does.
use super::{Cpu, CpuTimes, text};
use std::ffi::{CStr, c_char, c_int};

/// Reads a value of the kernel's; it is left as it was when there is none.
///
/// # Safety
/// `T` is the plain data the kernel has under this name.
unsafe fn sysctl<T>(name: &CStr, value: &mut T) -> Option<()> {
    let mut size = size_of::<T>();
    // SAFETY: the kernel writes at most `size` bytes.
    let rc = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut *value).cast(), &mut size, std::ptr::null_mut(), 0) };
    (rc == 0).then_some(())
}
#[allow(deprecated)]
fn host() -> libc::mach_port_t {
    // SAFETY: only names this machine.
    unsafe { libc::mach_host_self() }
}

/// `os.loadavg()`: over 1, 5 and 15 minutes.
pub fn loadavg() -> [f64; 3] {
    let mut avg = [0.0; 3];
    // SAFETY: room for the three asked for.
    unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
    avg
}
/// `os.uptime()`, in seconds: whole ones, as libuv counts them here.
pub fn uptime() -> f64 {
    let mut boot = libc::timeval { tv_sec: 0, tv_usec: 0 };
    // SAFETY: the kernel's type of it.
    if unsafe { sysctl(c"kern.boottime", &mut boot) }.is_none() {
        return 0.0;
    }
    // SAFETY: a null pointer is allowed.
    (unsafe { libc::time(std::ptr::null_mut()) } - boot.tv_sec) as f64
}
/// `os.totalmem()`, in bytes.
pub fn totalmem() -> i64 {
    let mut bytes = 0u64;
    // SAFETY: the kernel's type of it.
    let _ = unsafe { sysctl(c"hw.memsize", &mut bytes) };
    bytes as i64
}
/// `os.freemem()`, in bytes: the pages nothing is in, so far less than a new program could use.
#[allow(deprecated)]
pub fn freemem() -> i64 {
    // SAFETY: the count says how much room there is, in words.
    unsafe {
        let mut info: libc::vm_statistics = std::mem::zeroed();
        let mut count = (size_of::<libc::vm_statistics>() / size_of::<libc::integer_t>()) as libc::mach_msg_type_number_t;
        if libc::host_statistics(host(), libc::HOST_VM_INFO, (&raw mut info).cast(), &mut count) != libc::KERN_SUCCESS {
            return 0;
        }
        i64::from(info.free_count) * libc::sysconf(libc::_SC_PAGESIZE)
    }
}

/// `os.cpus()`.
#[allow(deprecated)]
pub fn cpus() -> Vec<Cpu> {
    let mut model = [0 as c_char; 512];
    // SAFETY: both are text.
    if unsafe { sysctl(c"machdep.cpu.brand_string", &mut model).or_else(|| sysctl(c"hw.model", &mut model)) }.is_none() {
        return Vec::new();
    }
    let mut hertz = 0u64;
    // SAFETY: the kernel's type of it.
    let _ = unsafe { sysctl(c"hw.cpufrequency", &mut hertz) };
    if hertz == 0 {
        // Apple's own processors do not tell; libuv takes this.
        hertz = 2_400_000_000;
    }
    // SAFETY: the kernel hands over an array of `count` loads, freed once.
    unsafe {
        let ms = 1000 / libc::sysconf(libc::_SC_CLK_TCK).max(1);
        let (mut count, mut words) = (0, 0);
        let mut loads: *mut c_int = std::ptr::null_mut();
        if libc::host_processor_info(host(), libc::PROCESSOR_CPU_LOAD_INFO, &mut count, &mut loads, &mut words) != libc::KERN_SUCCESS {
            return Vec::new();
        }
        let ticks = std::slice::from_raw_parts(loads.cast::<libc::processor_cpu_load_info>(), count as usize);
        let cpu = |load: &libc::processor_cpu_load_info| {
            let at = |state: c_int| i64::from(load.cpu_ticks[state as usize]) * ms;
            let times = CpuTimes {
                user: at(libc::CPU_STATE_USER),
                nice: at(libc::CPU_STATE_NICE),
                sys: at(libc::CPU_STATE_SYSTEM),
                idle: at(libc::CPU_STATE_IDLE),
                irq: 0,
            };
            Cpu { model: text(&model), speed: (hertz / 1_000_000) as i64, times }
        };
        let out = ticks.iter().map(cpu).collect();
        let bytes = words as usize * size_of::<libc::integer_t>();
        libc::vm_deallocate(libc::mach_task_self(), loads as libc::vm_address_t, bytes);
        out
    }
}
/// `os.availableParallelism()`: the processors that are on.
pub fn available_parallelism() -> i64 {
    let processors = |name: &&CStr| {
        let mut n: c_int = 0;
        // SAFETY: the kernel's type of all three.
        unsafe { sysctl(name, &mut n) }.filter(|()| n > 0).map(|()| i64::from(n))
    };
    [c"hw.activecpu", c"hw.logicalcpu", c"hw.ncpu"].iter().find_map(processors).unwrap_or(1)
}
