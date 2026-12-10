//! The operator's sudo password. Zeroized on drop, never printed.

use zeroize::{Zeroize, Zeroizing};

const INITIAL_CAP: usize = 128;

pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new() -> Self {
        Secret(Zeroizing::new(String::with_capacity(INITIAL_CAP)))
    }

    pub fn push(&mut self, c: char) {
        if self.0.len() + c.len_utf8() > self.0.capacity() {
            // Grow by hand so the old buffer is zeroized, not freed with copies in it.
            let mut bigger = Zeroizing::new(String::with_capacity(self.0.capacity() * 2));
            bigger.push_str(&self.0);
            self.0 = bigger; // old Zeroizing drops and wipes
        }
        self.0.push(c);
    }

    pub fn pop(&mut self) {
        if let Some(c) = self.0.chars().next_back() {
            let start = self.0.len() - c.len_utf8();
            // SAFETY: NUL bytes are valid UTF-8, and the string is truncated right after.
            unsafe { self.0.as_bytes_mut()[start..].zeroize() };
            self.0.truncate(start);
        }
    }

    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.zeroize();
    }

    /// A separate zeroizing copy, so two owners can each wipe their own.
    pub fn duplicate(&self) -> Secret {
        let mut d = Secret(Zeroizing::new(String::with_capacity(self.0.capacity().max(INITIAL_CAP))));
        d.0.push_str(&self.0);
        d
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Default for Secret {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A password held in its own page-aligned, whole-page, mlock'd allocation.
/// mlock is per page and does not nest, so sharing a page with another
/// allocation (or another LockedSecret) would let one munlock expose the other.
/// Wiped, then unlocked, then freed on drop.
#[cfg(feature = "clearance")]
pub struct LockedSecret {
    ptr: std::ptr::NonNull<u8>,
    layout: std::alloc::Layout,
    len: usize,
}

// SAFETY: the allocation is exclusively owned and only reached through &self/&mut self.
#[cfg(feature = "clearance")]
unsafe impl Send for LockedSecret {}
#[cfg(feature = "clearance")]
unsafe impl Sync for LockedSecret {}

#[cfg(feature = "clearance")]
impl LockedSecret {
    pub fn new(from: &Secret) -> Self {
        static WARN: std::sync::Once = std::sync::Once::new();
        let text = from.expose().as_bytes();
        let page = nix::unistd::sysconf(nix::unistd::SysconfVar::PAGE_SIZE)
            .ok()
            .flatten()
            .filter(|p| *p > 0)
            .map_or(4096, |p| p as usize);
        let size = text.len().max(INITIAL_CAP).div_ceil(page) * page;
        let layout = std::alloc::Layout::from_size_align(size, page).expect("page layout");
        // SAFETY: layout has non-zero size.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        let Some(ptr) = std::ptr::NonNull::new(raw) else {
            std::alloc::handle_alloc_error(layout);
        };
        // SAFETY: freshly allocated, at least text.len() bytes, no overlap.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), ptr.as_ptr(), text.len()) };
        // SAFETY: the range is exactly this live allocation.
        let r = unsafe { nix::sys::mman::mlock(ptr.cast(), size) };
        if let Err(e) = r {
            WARN.call_once(|| tracing::warn!("mlock failed, password may reach swap: {e}"));
        }
        LockedSecret { ptr, layout, len: text.len() }
    }

    pub fn copy(&self) -> Secret {
        // SAFETY: len bytes were copied from valid UTF-8 and never modified.
        let s = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.ptr.as_ptr(), self.len)) };
        let mut d = Secret(Zeroizing::new(String::with_capacity(s.len().max(INITIAL_CAP))));
        d.0.push_str(s);
        d
    }
}

#[cfg(feature = "clearance")]
impl Drop for LockedSecret {
    fn drop(&mut self) {
        // SAFETY: ptr/layout describe the live allocation made in `new`.
        unsafe {
            std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()).zeroize();
            let _ = nix::sys::mman::munlock(self.ptr.cast(), self.layout.size());
            std::alloc::dealloc(self.ptr.as_ptr(), self.layout);
        }
    }
}

#[cfg(feature = "clearance")]
impl std::fmt::Debug for LockedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LockedSecret(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_redacted() {
        let mut s = Secret::new();
        for c in "hunter2".chars() {
            s.push(c);
        }
        assert_eq!(format!("{:?}", s), "Secret(..)");
    }

    #[test]
    fn push_pop_count() {
        let mut s = Secret::new();
        for c in "hux".chars() {
            s.push(c);
        }
        s.pop();
        assert_eq!(s.chars(), 2);
        assert_eq!(s.expose(), "hu");
    }

    #[test]
    fn clear_empties() {
        let mut s = Secret::new();
        s.push('a');
        s.clear();
        assert!(s.is_empty());
        assert_eq!(s.expose(), "");
    }

    #[test]
    fn pop_wipes_removed_bytes() {
        let mut s = Secret::new();
        s.push('a');
        s.push('é');
        s.pop();
        assert_eq!(s.expose(), "a");
        let v = unsafe { s.0.as_mut_vec() };
        let spare = v.spare_capacity_mut();
        assert!(spare[..2].iter().all(|b| unsafe { b.assume_init() } == 0));
    }

    #[test]
    fn grows_past_initial_capacity() {
        let mut s = Secret::new();
        for _ in 0..300 {
            s.push('x');
        }
        assert_eq!(s.chars(), 300);
    }

    #[test]
    fn duplicate_is_independent() {
        let mut s = Secret::new();
        for c in "abc".chars() {
            s.push(c);
        }
        let d = s.duplicate();
        s.clear();
        assert_eq!(d.expose(), "abc");
        assert!(s.is_empty());
    }

    #[test]
    fn is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Secret>();
    }

    #[cfg(feature = "clearance")]
    #[test]
    fn locked_secrets_coexist_on_own_pages() {
        let mk = |t: &str| {
            let mut s = Secret::new();
            t.chars().for_each(|c| s.push(c));
            s
        };
        let a = LockedSecret::new(&mk("alpha"));
        let b = LockedSecret::new(&mk("bravo"));
        assert_eq!(a.ptr.as_ptr() as usize % 4096, 0);
        assert_eq!(b.ptr.as_ptr() as usize % 4096, 0);
        drop(a);
        assert_eq!(b.copy().expose(), "bravo");
    }
}
