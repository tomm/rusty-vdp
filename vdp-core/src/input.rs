//! VDU bytes waiting to be processed ahead of VDPSerial's: from
//! [`crate::RustyVdp::write_vdu`], or looked at before they were wanted.

/// A queue of bytes, from which several can be taken at once.
#[derive(Debug, Default)]
pub(crate) struct Injected {
    bytes: Vec<u8>,
    /// How many of `bytes` have been taken.
    taken: usize,
}

impl Injected {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.taken == self.bytes.len()
    }

    #[inline]
    pub(crate) fn front(&self) -> Option<&u8> {
        self.bytes.get(self.taken)
    }

    #[inline]
    pub(crate) fn pop_front(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.taken)?;
        self.taken += 1;
        Some(b)
    }

    /// The first `N` bytes, if there are as many.
    #[inline]
    pub(crate) fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let args = *self.bytes.get(self.taken..)?.first_chunk()?;
        self.taken += N;
        Some(args)
    }

    /// Take bytes up to the first that `wanted` is false for (which is not
    /// taken), into `out`: how many there were.
    pub(crate) fn take_while(&mut self, out: &mut [u8], wanted: impl Fn(u8) -> bool) -> usize {
        let mut n = 0;
        for (to, &from) in out.iter_mut().zip(&self.bytes[self.taken..]) {
            if !wanted(from) {
                break;
            }
            *to = from;
            n += 1;
        }

        self.taken += n;
        n
    }

    /// Put back a byte before the others.
    pub(crate) fn push_front(&mut self, b: u8) {
        if self.taken > 0 {
            self.taken -= 1;
            self.bytes[self.taken] = b;
        } else {
            self.bytes.insert(0, b);
        }
    }

    pub(crate) fn push_back(&mut self, b: u8) {
        self.push(&[b]);
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        // Those taken make room, once there are none left or many.
        if self.is_empty() {
            self.bytes.clear();
            self.taken = 0;
        } else if self.taken >= 1024 {
            self.bytes.drain(..self.taken);
            self.taken = 0;
        }

        self.bytes.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_come_out_in_order() {
        let mut q = Injected::default();
        assert!(q.is_empty());
        assert_eq!((q.pop_front(), q.take::<1>()), (None, None));
        assert_eq!(q.front(), None);

        q.push(b"abcdef");
        assert_eq!(q.pop_front(), Some(b'a'));
        assert_eq!(q.take(), Some(*b"bc"));
        assert_eq!(q.take::<4>(), None);

        q.push_front(b'C');
        q.push_back(b'g');
        assert_eq!(q.front(), Some(&b'C'));
        assert_eq!(q.take(), Some(*b"Cdefg"));
        assert!(q.is_empty());

        q.push(b"abc!d");
        let mut out = [0; 8];
        assert_eq!(q.take_while(&mut out[..2], |c| c != b'!'), 2);
        assert_eq!(q.take_while(&mut out[2..], |c| c != b'!'), 1);
        assert_eq!(q.take_while(&mut out[3..], |c| c != b'!'), 0);
        assert_eq!((&out[..3], q.take()), (&b"abc"[..], Some(*b"!d")));

        q.push_front(b'x');
        assert_eq!((q.pop_front(), q.pop_front()), (Some(b'x'), None));
        q.push(b"y");
        q.push_front(b'x');
        assert_eq!(q.take(), Some(*b"xy"));

        let mut want = 0;
        for i in 0..5000u32 {
            q.push(&[i as u8, (i >> 8) as u8]);
            if i % 3 != 0 {
                assert_eq!(q.take(), Some([want as u8, (want >> 8) as u8]));
                want += 1;
            }
        }
        assert!(q.bytes.len() < 2 * 5000);
    }
}
