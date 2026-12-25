//! A pattern of dots worked out from a public key, so nothing has to be downloaded.

/// How big one dot is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DotSize {
    Small,
    Medium,
    Large,
}

/// Three rows of three dots, one of them highlighted.
///
/// There are only 177,147 of these, so two people can have the same one. It helps to tell
/// people apart, but does not prove who someone is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Avatar {
    /// Left to right, then top to bottom.
    pub dots: [DotSize; 9],
    /// Which of `dots` stands out.
    pub highlighted: usize,
}

impl Avatar {
    /// Changing anything here gives everyone a new avatar.
    pub(super) fn new(key: &[u8; 32]) -> Self {
        let mut hash = hash(key);
        // The next digit of the hash, in the given base.
        let mut next = |base: u64| {
            let digit = hash % base;
            hash /= base;
            digit
        };
        // Always below nine, so the conversion cannot fail.
        let highlighted = usize::try_from(next(9)).unwrap_or_default();
        let dots = std::array::from_fn(|_| match next(3) {
            0 => DotSize::Small,
            1 => DotSize::Medium,
            _ => DotSize::Large,
        });
        Self { dots, highlighted }
    }
}

/// FNV-1a, then the final mixing step of `MurmurHash3`, so that every key byte affects every
/// dot. Written out here because Rust's own hasher may change between versions.
fn hash(key: &[u8; 32]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash = (hash ^ (hash >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash = (hash ^ (hash >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}
