//! Global allocator for the long-running Server Host binaries (ADR-0272).
//!
//! The Linux Host ships as static musl binaries, and musl's allocator keeps
//! the memory it frees: the controller's RSS ratcheted up with every terminal
//! snapshot it parsed (a re-attach reads ~14 MB of JSON), reaching 2.3 GB after
//! three days while its live heap stayed flat. mimalloc returns freed memory to
//! the system. Other platforms keep the system allocator. Only binaries that
//! declare it as their `#[global_allocator]` use it; the desktop app does not.

#[cfg(target_os = "linux")]
pub use mimalloc::MiMalloc as HostAllocator;
#[cfg(not(target_os = "linux"))]
pub use std::alloc::System as HostAllocator;

#[cfg(test)]
mod tests {
    #[test]
    fn host_allocator_is_mimalloc_only_on_linux() {
        let name = std::any::type_name::<super::HostAllocator>();
        if cfg!(target_os = "linux") {
            assert!(name.contains("mimalloc"), "{name}");
        } else {
            assert_eq!(name, std::any::type_name::<std::alloc::System>());
        }
    }
}
