//! Save-state plumbing: one traversal function per device serves both directions.
//!
//! A device implements `state(&mut self, s: &mut dyn Stream)` once and names every field in the same order; a
//! [`Writer`] copies the values out, a [`Reader`] overwrites them. Devices destructure `self` exhaustively, so a field
//! added later without being saved is a compile error.

/// Direction-agnostic field access: after the call the value is what is in the stream (reader) or has been
/// appended to it (writer).
pub trait Stream {
    fn u8(&mut self, v: &mut u8);
    fn u16(&mut self, v: &mut u16);
    fn u32(&mut self, v: &mut u32);
    fn u64(&mut self, v: &mut u64);
    /// Fixed-size block.
    fn bytes(&mut self, v: &mut [u8]);
    /// Element count of a variable-length sequence of `elem`-byte elements: written as is; read, and checked against
    /// the bytes left in the stream (a count that cannot fit marks the stream corrupt and reads as 0).
    fn count(&mut self, n: &mut usize, elem: usize);

    fn bool(&mut self, v: &mut bool) {
        let mut b = *v as u8;
        self.u8(&mut b);
        *v = b != 0;
    }
    fn i16(&mut self, v: &mut i16) {
        let mut b = *v as u16;
        self.u16(&mut b);
        *v = b as i16;
    }
    fn i32(&mut self, v: &mut i32) {
        let mut b = *v as u32;
        self.u32(&mut b);
        *v = b as i32;
    }
    fn usize(&mut self, v: &mut usize) {
        let mut b = *v as u64;
        self.u64(&mut b);
        *v = b as usize;
    }
    fn u16s(&mut self, v: &mut [u16]) {
        v.iter_mut().for_each(|x| self.u16(x));
    }
    fn i16s(&mut self, v: &mut [i16]) {
        v.iter_mut().for_each(|x| self.i16(x));
    }
    fn u32s(&mut self, v: &mut [u32]) {
        v.iter_mut().for_each(|x| self.u32(x));
    }
    fn i32s(&mut self, v: &mut [i32]) {
        v.iter_mut().for_each(|x| self.i32(x));
    }
    fn u8_vec(&mut self, v: &mut Vec<u8>) {
        let mut n = v.len();
        self.count(&mut n, 1);
        v.resize(n, 0);
        self.bytes(v);
    }
    fn u16_vec(&mut self, v: &mut Vec<u16>) {
        let mut n = v.len();
        self.count(&mut n, 2);
        v.resize(n, 0);
        self.u16s(v);
    }
    fn u32_vec(&mut self, v: &mut Vec<u32>) {
        let mut n = v.len();
        self.count(&mut n, 4);
        v.resize(n, 0);
        self.u32s(v);
    }
    fn i16_vec(&mut self, v: &mut Vec<i16>) {
        let mut n = v.len();
        self.count(&mut n, 2);
        v.resize(n, 0);
        self.i16s(v);
    }
}

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Stream for Writer {
    fn u8(&mut self, v: &mut u8) {
        self.buf.push(*v);
    }
    fn u16(&mut self, v: &mut u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: &mut u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: &mut u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &mut [u8]) {
        self.buf.extend_from_slice(v);
    }
    fn count(&mut self, n: &mut usize, _elem: usize) {
        self.buf.extend_from_slice(&(*n as u64).to_le_bytes());
    }
}

pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    bad: bool,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader {
            buf,
            pos: 0,
            bad: false,
        }
    }

    fn take<const N: usize>(&mut self) -> [u8; N] {
        let mut o = [0u8; N];
        match self.buf.get(self.pos..self.pos + N) {
            Some(s) => {
                o.copy_from_slice(s);
                self.pos += N;
            }
            None => self.bad = true,
        }
        o
    }

    /// Ok when every read was satisfied and the whole stream was consumed.
    pub fn finish(self) -> Result<(), String> {
        if self.bad {
            Err("state is truncated or corrupt".into())
        } else if self.pos != self.buf.len() {
            Err(format!(
                "state has {} trailing bytes",
                self.buf.len() - self.pos
            ))
        } else {
            Ok(())
        }
    }
}

impl Stream for Reader<'_> {
    fn u8(&mut self, v: &mut u8) {
        *v = self.take::<1>()[0];
    }
    fn u16(&mut self, v: &mut u16) {
        *v = u16::from_le_bytes(self.take());
    }
    fn u32(&mut self, v: &mut u32) {
        *v = u32::from_le_bytes(self.take());
    }
    fn u64(&mut self, v: &mut u64) {
        *v = u64::from_le_bytes(self.take());
    }
    fn bytes(&mut self, v: &mut [u8]) {
        match self.buf.get(self.pos..self.pos + v.len()) {
            Some(s) => {
                v.copy_from_slice(s);
                self.pos += v.len();
            }
            None => self.bad = true,
        }
    }
    fn count(&mut self, n: &mut usize, elem: usize) {
        let c = u64::from_le_bytes(self.take());
        let left = (self.buf.len() - self.pos.min(self.buf.len())) as u64;
        if c.checked_mul(elem as u64).is_none_or(|b| b > left) {
            self.bad = true;
            *n = 0;
        } else {
            *n = c as usize;
        }
    }
}
