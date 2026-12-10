//! Random bytes from the operating system: /dev/urandom, or BCryptGenRandom on Windows, which has no
//! /dev/urandom. For CHAP challenges and NVMe host identifiers.

use std::io;

/// Fills `buf` from the operating system's random source.
pub fn fill(buf: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                algorithm: *mut core::ffi::c_void,
                buffer: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: `chunk` is writable for its length; with the system-preferred flag the algorithm
            // handle is null.
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(io::Error::other(format!(
                    "BCryptGenRandom failed: NTSTATUS {:#010x}",
                    status as u32
                )));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_system_gives_random_bytes() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        super::fill(&mut a).unwrap();
        super::fill(&mut b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0; 32]);
    }
}
