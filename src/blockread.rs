//! Read runs of rows of array columns in one call (see blockread.cc).

use anyhow::{Result, bail};
use rubbl_casatables::Complex;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

unsafe extern "C" {
    fn rustyms_table_open(path: *const c_char, err: *mut c_char, errlen: usize) -> *mut c_void;
    fn rustyms_table_close(t: *mut c_void);
    fn rustyms_read_rows(
        t: *mut c_void,
        col: *const c_char,
        dtype: c_int,
        dims: *const u64,
        ndim: c_int,
        row0: u64,
        nrow: u64,
        out: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn rustyms_column_seqnr(t: *mut c_void, col: *const c_char) -> c_int;
    fn rustyms_willneed(path: *const c_char, offset: u64, len: u64);
}

/// Ask the kernel to read a file region into the page cache in the background.
pub fn willneed(path: &CStr, offset: u64, len: u64) {
    unsafe { rustyms_willneed(path.as_ptr(), offset, len) }
}

/// Element types the block reader handles.
pub trait Element: Copy {
    const DTYPE: c_int;
}
impl Element for bool {
    const DTYPE: c_int = 0;
}
impl Element for f32 {
    const DTYPE: c_int = 1;
}
impl Element for f64 {
    const DTYPE: c_int = 2;
}
impl Element for Complex<f32> {
    const DTYPE: c_int = 3;
}

/// A casacore table opened for block reads. Like every casacore object it
/// must only be used from one thread at a time.
pub struct BlockTable(*mut c_void);

// It may move between threads (just not be shared): casacore has no thread affinity.
unsafe impl Send for BlockTable {}

impl BlockTable {
    pub fn open(path: &Path) -> Result<Self> {
        let p = CString::new(path.to_string_lossy().as_bytes())?;
        let mut err = [0 as c_char; 512];
        let t = unsafe { rustyms_table_open(p.as_ptr(), err.as_mut_ptr(), err.len()) };
        if t.is_null() {
            bail!("opening {}: {}", path.display(), unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        Ok(BlockTable(t))
    }

    /// Read rows `row0..row0 + nrow` of `col`, whose cells all have shape
    /// `dims` (first axis fastest), into `out`.
    pub fn read<T: Element>(&mut self, col: &CStr, dims: &[u64], row0: u64, nrow: u64, out: &mut [T]) -> Result<()> {
        let n = dims.iter().product::<u64>() * nrow;
        assert_eq!(out.len() as u64, n, "buffer size must match the rows read");
        let mut err = [0 as c_char; 512];
        let rv = unsafe {
            rustyms_read_rows(
                self.0,
                col.as_ptr(),
                T::DTYPE,
                dims.as_ptr(),
                dims.len() as c_int,
                row0,
                nrow,
                out.as_mut_ptr().cast(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rv != 0 {
            bail!("reading {} rows {row0}..{}: {}", col.to_string_lossy(), row0 + nrow, unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        Ok(())
    }
}

impl BlockTable {
    /// The sequence number of the data manager storing `col` (its files
    /// are table.f<seqnr>*).
    pub fn column_seqnr(&mut self, col: &CStr) -> Option<u32> {
        u32::try_from(unsafe { rustyms_column_seqnr(self.0, col.as_ptr()) }).ok()
    }
}

impl Drop for BlockTable {
    fn drop(&mut self) {
        unsafe { rustyms_table_close(self.0) }
    }
}
