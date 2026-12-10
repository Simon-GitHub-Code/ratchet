use std::fmt::{self, Write as _};

const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const SHA512_H0: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const SHA512_K: [u64; 80] = [
    0x428a_2f98_d728_ae22,
    0x7137_4491_23ef_65cd,
    0xb5c0_fbcf_ec4d_3b2f,
    0xe9b5_dba5_8189_dbbc,
    0x3956_c25b_f348_b538,
    0x59f1_11f1_b605_d019,
    0x923f_82a4_af19_4f9b,
    0xab1c_5ed5_da6d_8118,
    0xd807_aa98_a303_0242,
    0x1283_5b01_4570_6fbe,
    0x2431_85be_4ee4_b28c,
    0x550c_7dc3_d5ff_b4e2,
    0x72be_5d74_f27b_896f,
    0x80de_b1fe_3b16_96b1,
    0x9bdc_06a7_25c7_1235,
    0xc19b_f174_cf69_2694,
    0xe49b_69c1_9ef1_4ad2,
    0xefbe_4786_384f_25e3,
    0x0fc1_9dc6_8b8c_d5b5,
    0x240c_a1cc_77ac_9c65,
    0x2de9_2c6f_592b_0275,
    0x4a74_84aa_6ea6_e483,
    0x5cb0_a9dc_bd41_fbd4,
    0x76f9_88da_8311_53b5,
    0x983e_5152_ee66_dfab,
    0xa831_c66d_2db4_3210,
    0xb003_27c8_98fb_213f,
    0xbf59_7fc7_beef_0ee4,
    0xc6e0_0bf3_3da8_8fc2,
    0xd5a7_9147_930a_a725,
    0x06ca_6351_e003_826f,
    0x1429_2967_0a0e_6e70,
    0x27b7_0a85_46d2_2ffc,
    0x2e1b_2138_5c26_c926,
    0x4d2c_6dfc_5ac4_2aed,
    0x5338_0d13_9d95_b3df,
    0x650a_7354_8baf_63de,
    0x766a_0abb_3c77_b2a8,
    0x81c2_c92e_47ed_aee6,
    0x9272_2c85_1482_353b,
    0xa2bf_e8a1_4cf1_0364,
    0xa81a_664b_bc42_3001,
    0xc24b_8b70_d0f8_9791,
    0xc76c_51a3_0654_be30,
    0xd192_e819_d6ef_5218,
    0xd699_0624_5565_a910,
    0xf40e_3585_5771_202a,
    0x106a_a070_32bb_d1b8,
    0x19a4_c116_b8d2_d0c8,
    0x1e37_6c08_5141_ab53,
    0x2748_774c_df8e_eb99,
    0x34b0_bcb5_e19b_48a8,
    0x391c_0cb3_c5c9_5a63,
    0x4ed8_aa4a_e341_8acb,
    0x5b9c_ca4f_7763_e373,
    0x682e_6ff3_d6b2_b8a3,
    0x748f_82ee_5def_b2fc,
    0x78a5_636f_4317_2f60,
    0x84c8_7814_a1f0_ab72,
    0x8cc7_0208_1a64_39ec,
    0x90be_fffa_2363_1e28,
    0xa450_6ceb_de82_bde9,
    0xbef9_a3f7_b2c6_7915,
    0xc671_78f2_e372_532b,
    0xca27_3ece_ea26_619c,
    0xd186_b8c7_21c0_c207,
    0xeada_7dd6_cde0_eb1e,
    0xf57d_4f7f_ee6e_d178,
    0x06f0_67aa_7217_6fba,
    0x0a63_7dc5_a2c8_98a6,
    0x113f_9804_bef9_0dae,
    0x1b71_0b35_131c_471b,
    0x28db_77f5_2304_7d84,
    0x32ca_ab7b_40c7_2493,
    0x3c9e_be0a_15c9_bebc,
    0x431d_67c4_9c10_0d4c,
    0x4cc5_d4be_cb3e_42b6,
    0x597f_299c_fc65_7e2a,
    0x5fcb_6fab_3ad6_faec,
    0x6c44_198c_4a47_5817,
];

const M51: u64 = (1u64 << 51) - 1;
const P0: u64 = M51 - 18;

const FE_ZERO: Fe = Fe([0, 0, 0, 0, 0]);
const FE_ONE: Fe = Fe([1, 0, 0, 0, 0]);
const FE_D: Fe = Fe([
    0x3_4dca_1359_78a3,
    0x1_a828_3b15_6ebd,
    0x5_e7a2_6001_c029,
    0x7_39c6_63a0_3cbb,
    0x5_2036_cee2_b6ff,
]);
const FE_D2: Fe = Fe([
    0x6_9b94_26b2_f159,
    0x3_5050_762a_dd7a,
    0x3_cf44_c003_8052,
    0x6_738c_c740_7977,
    0x2_406d_9dc5_6dff,
]);
const FE_SQRT_M1: Fe = Fe([
    0x6_1b27_4a0e_a0b0,
    0x0_d5a5_fc8f_189d,
    0x7_ef5e_9cbd_0c60,
    0x7_8595_a680_4c9e,
    0x2_b832_4804_fc1d,
]);
const BASE_X: Fe = Fe([
    0x6_2d60_8f25_d51a,
    0x4_12a4_b4f6_592a,
    0x7_5b71_71a4_b31d,
    0x1_ff60_5271_18fe,
    0x2_1693_6d3c_d6e5,
]);
const BASE_Y: Fe = Fe([
    0x6_6666_6666_6658,
    0x4_cccc_cccc_cccc,
    0x1_9999_9999_9999,
    0x3_3333_3333_3333,
    0x6_6666_6666_6666,
]);

const EXP_P_MINUS_2: [u8; 32] = [
    0xeb, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
];

const EXP_P_MINUS_5_DIV_8: [u8; 32] = [
    0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x0f,
];

const P_BYTES: [u8; 32] = [
    0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
];

const L_BYTES: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

const L_U64: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    OddHexLength,
    InvalidHexByte(usize),
    InvalidLength { expected: usize, actual: usize },
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OddHexLength => write!(f, "hex string must have even length"),
            Self::InvalidHexByte(pos) => write!(f, "invalid hex character at byte {pos}"),
            Self::InvalidLength { expected, actual } => {
                write!(f, "expected {expected} bytes, got {actual}")
            }
        }
    }
}

impl std::error::Error for CryptoError {}

#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn decode_hex(input: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = input.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(CryptoError::OddHexLength);
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i]).ok_or(CryptoError::InvalidHexByte(i))?;
        let lo = hex_nibble(bytes[i + 1]).ok_or(CryptoError::InvalidHexByte(i + 1))?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Ok(out)
}

#[allow(clippy::missing_errors_doc)]
pub fn decode_hex_array<const N: usize>(input: &str) -> Result<[u8; N], CryptoError> {
    let vec = decode_hex(input)?;
    let actual = vec.len();
    vec.try_into().map_err(|_| CryptoError::InvalidLength {
        expected: N,
        actual,
    })
}

#[allow(clippy::many_single_char_names)]
fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let j = i * 4;
        *slot = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    let delta = [a, b, c, d, e, f, g, h];
    for i in 0..8 {
        state[i] = state[i].wrapping_add(delta[i]);
    }
}

#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_H0;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    let mut block = [0u8; 64];
    for chunk in padded.chunks_exact(64) {
        block.copy_from_slice(chunk);
        sha256_compress(&mut state, &block);
    }
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    encode_hex(&sha256(data))
}

#[allow(clippy::many_single_char_names)]
fn sha512_compress(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut w = [0u64; 80];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let j = i * 8;
        *slot = u64::from_be_bytes([
            block[j],
            block[j + 1],
            block[j + 2],
            block[j + 3],
            block[j + 4],
            block[j + 5],
            block[j + 6],
            block[j + 7],
        ]);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA512_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    let delta = [a, b, c, d, e, f, g, h];
    for i in 0..8 {
        state[i] = state[i].wrapping_add(delta[i]);
    }
}

#[must_use]
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut state = SHA512_H0;
    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 144);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 128 != 112 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    let mut block = [0u8; 128];
    for chunk in padded.chunks_exact(128) {
        block.copy_from_slice(chunk);
        sha512_compress(&mut state, &block);
    }
    let mut out = [0u8; 64];
    for (i, word) in state.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[derive(Clone, Copy)]
struct Fe([u64; 5]);

impl Fe {
    fn reduce(mut limbs: [u64; 5]) -> Self {
        for _ in 0..2 {
            let c0 = limbs[0] >> 51;
            limbs[0] &= M51;
            limbs[1] += c0;
            let c1 = limbs[1] >> 51;
            limbs[1] &= M51;
            limbs[2] += c1;
            let c2 = limbs[2] >> 51;
            limbs[2] &= M51;
            limbs[3] += c2;
            let c3 = limbs[3] >> 51;
            limbs[3] &= M51;
            limbs[4] += c3;
            let c4 = limbs[4] >> 51;
            limbs[4] &= M51;
            limbs[0] += c4 * 19;
        }
        Self(limbs)
    }

    #[allow(clippy::many_single_char_names)]
    fn add(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + 2 * P0 - rhs.0[0],
            self.0[1] + 2 * M51 - rhs.0[1],
            self.0[2] + 2 * M51 - rhs.0[2],
            self.0[3] + 2 * M51 - rhs.0[3],
            self.0[4] + 2 * M51 - rhs.0[4],
        ])
    }

    fn neg(self) -> Self {
        FE_ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.0;
        let b = rhs.0;
        let mut t = [0u128; 5];
        for i in 0..5 {
            for j in 0..5 {
                let prod = u128::from(a[i]) * u128::from(b[j]);
                if i + j < 5 {
                    t[i + j] += prod;
                } else {
                    t[i + j - 5] += prod * 19;
                }
            }
        }
        let mut limbs = [0u64; 5];
        let mut carry = 0u128;
        #[allow(clippy::cast_possible_truncation)]
        for i in 0..5 {
            let sum = t[i] + carry;
            limbs[i] = (sum as u64) & M51;
            carry = sum >> 51;
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            limbs[0] += (carry as u64) * 19;
        }
        Self::reduce(limbs)
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn ct_select(cond: u8, when_one: Self, when_zero: Self) -> Self {
        let mask = u64::from(cond).wrapping_neg();
        Self([
            (when_one.0[0] & mask) | (when_zero.0[0] & !mask),
            (when_one.0[1] & mask) | (when_zero.0[1] & !mask),
            (when_one.0[2] & mask) | (when_zero.0[2] & !mask),
            (when_one.0[3] & mask) | (when_zero.0[3] & !mask),
            (when_one.0[4] & mask) | (when_zero.0[4] & !mask),
        ])
    }

    fn pow_bytes(self, exp: &[u8; 32]) -> Self {
        let mut acc = FE_ONE;
        let mut base = self;
        for byte in exp {
            for bit in 0..8 {
                let take = (byte >> bit) & 1;
                let next = acc.mul(base);
                acc = Self::ct_select(take, next, acc);
                base = base.sq();
            }
        }
        acc
    }

    fn invert(self) -> Self {
        self.pow_bytes(&EXP_P_MINUS_2)
    }

    fn from_bytes_masked(bytes: &[u8; 32]) -> Self {
        let mut w = [0u64; 4];
        for (i, slot) in w.iter_mut().enumerate() {
            let j = i * 8;
            *slot = u64::from_le_bytes([
                bytes[j],
                bytes[j + 1],
                bytes[j + 2],
                bytes[j + 3],
                bytes[j + 4],
                bytes[j + 5],
                bytes[j + 6],
                bytes[j + 7],
            ]);
        }
        let l0 = w[0] & M51;
        let l1 = ((w[0] >> 51) | (w[1] << 13)) & M51;
        let l2 = ((w[1] >> 38) | (w[2] << 26)) & M51;
        let l3 = ((w[2] >> 25) | (w[3] << 39)) & M51;
        let l4 = (w[3] >> 12) & M51;
        Self([l0, l1, l2, l3, l4])
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut h = Self::reduce(self.0).0;
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;
        h[0] += 19 * q;
        let c0 = h[0] >> 51;
        h[0] &= M51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= M51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= M51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= M51;
        h[4] += c3;
        h[4] &= M51;

        let w0 = h[0] | (h[1] << 51);
        let w1 = (h[1] >> 13) | (h[2] << 38);
        let w2 = (h[2] >> 26) | (h[3] << 25);
        let w3 = (h[3] >> 39) | (h[4] << 12);
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    fn eq_ct(self, rhs: Self) -> bool {
        ct_eq(&self.to_bytes(), &rhs.to_bytes())
    }
}

fn le_lt_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut i = 32;
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

#[derive(Clone, Copy)]
struct ExtPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl ExtPoint {
    const IDENTITY: Self = Self {
        x: FE_ZERO,
        y: FE_ONE,
        z: FE_ONE,
        t: FE_ZERO,
    };

    fn base() -> Self {
        Self {
            x: BASE_X,
            y: BASE_Y,
            z: FE_ONE,
            t: BASE_X.mul(BASE_Y),
        }
    }

    #[allow(clippy::many_single_char_names)]
    fn add(self, rhs: Self) -> Self {
        let a = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let b = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let c = self.t.mul(FE_D2).mul(rhs.t);
        let d = self.z.add(self.z).mul(rhs.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn ct_select(cond: u8, when_one: Self, when_zero: Self) -> Self {
        Self {
            x: Fe::ct_select(cond, when_one.x, when_zero.x),
            y: Fe::ct_select(cond, when_one.y, when_zero.y),
            z: Fe::ct_select(cond, when_one.z, when_zero.z),
            t: Fe::ct_select(cond, when_one.t, when_zero.t),
        }
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        let mut base = self;
        for byte in scalar {
            for bit in 0..8 {
                let take = (byte >> bit) & 1;
                let added = acc.add(base);
                acc = Self::ct_select(take, added, acc);
                base = base.add(base);
            }
        }
        acc
    }

    fn compress(self) -> [u8; 32] {
        let z_inv = self.z.invert();
        let x = self.x.mul(z_inv).to_bytes();
        let mut y = self.y.mul(z_inv).to_bytes();
        y[31] |= (x[0] & 1) << 7;
        y
    }

    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let sign = (bytes[31] >> 7) & 1;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7f;
        if !le_lt_32(&y_bytes, &P_BYTES) {
            return None;
        }
        let y = Fe::from_bytes_masked(&y_bytes);
        let y2 = y.sq();
        let u = y2.sub(FE_ONE);
        let v = FE_D.mul(y2).add(FE_ONE);
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow_bytes(&EXP_P_MINUS_5_DIV_8));
        let vx2 = v.mul(x.sq());
        if !vx2.eq_ct(u) {
            if vx2.eq_ct(u.neg()) {
                x = x.mul(FE_SQRT_M1);
            } else {
                return None;
            }
        }
        let x_bytes = x.to_bytes();
        if x_bytes == [0u8; 32] && sign == 1 {
            return None;
        }
        if (x_bytes[0] & 1) != sign {
            x = x.neg();
        }
        Some(Self {
            x,
            y,
            z: FE_ONE,
            t: x.mul(y),
        })
    }
}

fn shift_left_u64x9(limbs: &[u64; 4], shift: usize) -> [u64; 9] {
    let mut out = [0u64; 9];
    let word_shift = shift / 64;
    let bit_shift = shift % 64;
    for i in 0..4 {
        out[i + word_shift] |= limbs[i] << bit_shift;
        if bit_shift > 0 {
            out[i + word_shift + 1] |= limbs[i] >> (64 - bit_shift);
        }
    }
    out
}

fn ge_u64x9(a: &[u64; 9], b: &[u64; 9]) -> bool {
    let mut i = 9;
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

fn sub_assign_u64x9(a: &mut [u64; 9], b: &[u64; 9]) {
    let mut borrow = 0u64;
    for i in 0..9 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = u64::from(b1) + u64::from(b2);
    }
}

fn reduce_u64x9_mod_l(mut val: [u64; 9]) -> [u8; 32] {
    for shift in (0..=260).rev() {
        let shifted = shift_left_u64x9(&L_U64, shift);
        if ge_u64x9(&val, &shifted) {
            sub_assign_u64x9(&mut val, &shifted);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&val[i].to_le_bytes());
    }
    out
}

fn reduce_mod_l(wide: &[u8; 64]) -> [u8; 32] {
    let mut val = [0u64; 9];
    for (i, slot) in val.iter_mut().enumerate().take(8) {
        let j = i * 8;
        *slot = u64::from_le_bytes([
            wide[j],
            wide[j + 1],
            wide[j + 2],
            wide[j + 3],
            wide[j + 4],
            wide[j + 5],
            wide[j + 6],
            wide[j + 7],
        ]);
    }
    reduce_u64x9_mod_l(val)
}

fn bytes32_to_u64x4(bytes: &[u8; 32]) -> [u64; 4] {
    let mut out = [0u64; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        let j = i * 8;
        *slot = u64::from_le_bytes([
            bytes[j],
            bytes[j + 1],
            bytes[j + 2],
            bytes[j + 3],
            bytes[j + 4],
            bytes[j + 5],
            bytes[j + 6],
            bytes[j + 7],
        ]);
    }
    out
}

fn scalar_mul_add_mod_l(k: &[u8; 32], a: &[u8; 32], r: &[u8; 32]) -> [u8; 32] {
    let kw = bytes32_to_u64x4(k);
    let aw = bytes32_to_u64x4(a);
    let rw = bytes32_to_u64x4(r);
    let mut acc = [0u128; 9];
    for i in 0..4 {
        acc[i] = u128::from(rw[i]);
    }
    for i in 0..4 {
        for j in 0..4 {
            let prod = u128::from(kw[i]) * u128::from(aw[j]);
            let lo = prod & u128::from(u64::MAX);
            let hi = prod >> 64;
            acc[i + j] += lo;
            acc[i + j + 1] += hi;
        }
    }
    let mut limbs = [0u64; 9];
    let mut carry = 0u128;
    #[allow(clippy::cast_possible_truncation)]
    for i in 0..9 {
        let sum = acc[i] + carry;
        limbs[i] = (sum & u128::from(u64::MAX)) as u64;
        carry = sum >> 64;
    }
    reduce_u64x9_mod_l(limbs)
}

fn clamp_scalar(mut bytes: [u8; 32]) -> [u8; 32] {
    bytes[0] &= 0xf8;
    bytes[31] &= 0x7f;
    bytes[31] |= 0x40;
    bytes
}

#[must_use]
pub fn ed25519_public_key(seed: &[u8; 32]) -> [u8; 32] {
    let digest = sha512(seed);
    let mut lower = [0u8; 32];
    lower.copy_from_slice(&digest[0..32]);
    let scalar = clamp_scalar(lower);
    ExtPoint::base().scalar_mul(&scalar).compress()
}

#[must_use]
pub fn ed25519_sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let digest = sha512(seed);
    let mut lower = [0u8; 32];
    lower.copy_from_slice(&digest[0..32]);
    let a = clamp_scalar(lower);
    let prefix = &digest[32..64];
    let pubkey = ExtPoint::base().scalar_mul(&a).compress();

    let mut r_input = Vec::with_capacity(32 + message.len());
    r_input.extend_from_slice(prefix);
    r_input.extend_from_slice(message);
    let r = reduce_mod_l(&sha512(&r_input));
    let r_enc = ExtPoint::base().scalar_mul(&r).compress();

    let mut k_input = Vec::with_capacity(64 + message.len());
    k_input.extend_from_slice(&r_enc);
    k_input.extend_from_slice(&pubkey);
    k_input.extend_from_slice(message);
    let k = reduce_mod_l(&sha512(&k_input));

    let s = scalar_mul_add_mod_l(&k, &a, &r);
    let mut sig = [0u8; 64];
    sig[0..32].copy_from_slice(&r_enc);
    sig[32..64].copy_from_slice(&s);
    sig
}

#[must_use]
pub fn ed25519_verify(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let mut r_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[0..32]);
    s_bytes.copy_from_slice(&signature[32..64]);
    if !le_lt_32(&s_bytes, &L_BYTES) {
        return false;
    }
    let Some(a_point) = ExtPoint::decompress(public_key) else {
        return false;
    };
    let Some(r_point) = ExtPoint::decompress(&r_bytes) else {
        return false;
    };
    let mut k_input = Vec::with_capacity(64 + message.len());
    k_input.extend_from_slice(&r_bytes);
    k_input.extend_from_slice(public_key);
    k_input.extend_from_slice(message);
    let k = reduce_mod_l(&sha512(&k_input));

    let lhs = ExtPoint::base().scalar_mul(&s_bytes).compress();
    let rhs = r_point.add(a_point.scalar_mul(&k)).compress();
    ct_eq(&lhs, &rhs)
}

#[cfg(test)]
mod tests {
    use super::{
        CryptoError, ExtPoint, L_BYTES, P_BYTES, ct_eq, decode_hex, decode_hex_array,
        ed25519_public_key, ed25519_sign, ed25519_verify, encode_hex, reduce_mod_l, sha256_hex,
        sha512,
    };

    #[test]
    fn sha256_matches_fips_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn sha512_matches_fips_vectors() {
        assert_eq!(
            encode_hex(&sha512(b"")),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            encode_hex(&sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn hex_and_ct_eq_cover_valid_and_error_paths() {
        assert_eq!(decode_hex("0aAF").ok(), Some(vec![0x0a, 0xaf]));
        assert_eq!(decode_hex("abc"), Err(CryptoError::OddHexLength));
        assert_eq!(decode_hex("0g"), Err(CryptoError::InvalidHexByte(1)));
        assert_eq!(decode_hex("z0"), Err(CryptoError::InvalidHexByte(0)));
        assert_eq!(
            decode_hex_array::<4>("0102"),
            Err(CryptoError::InvalidLength {
                expected: 4,
                actual: 2,
            })
        );
        assert!(format!("{}", CryptoError::OddHexLength).contains("even length"));
        assert!(format!("{}", CryptoError::InvalidHexByte(3)).contains("byte 3"));
        assert!(
            format!(
                "{}",
                CryptoError::InvalidLength {
                    expected: 32,
                    actual: 4,
                }
            )
            .contains("expected 32 bytes")
        );
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn ed25519_matches_rfc_8032_vectors_1_to_3() {
        let vectors = [
            (
                "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
                "",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                 5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            ),
            (
                "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
                "72",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
                 085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
            ),
            (
                "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
                "af82",
                "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
                 18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
            ),
        ];

        for (seed_hex, msg_hex, expected_pk_hex, expected_sig_hex) in vectors {
            let seed_res = decode_hex_array::<32>(seed_hex);
            assert!(seed_res.is_ok());
            let seed = seed_res.unwrap_or([0u8; 32]);
            let msg_res = decode_hex(msg_hex);
            assert!(msg_res.is_ok());
            let msg = msg_res.unwrap_or_default();
            let pk = ed25519_public_key(&seed);
            assert_eq!(encode_hex(&pk), expected_pk_hex);
            let sig = ed25519_sign(&seed, &msg);
            assert_eq!(encode_hex(&sig), expected_sig_hex);
            assert!(ed25519_verify(&pk, &msg, &sig));
            let mut tampered_msg = msg.clone();
            tampered_msg.push(0x01);
            assert!(!ed25519_verify(&pk, &tampered_msg, &sig));
            let mut tampered_sig = sig;
            tampered_sig[0] ^= 0x01;
            assert!(!ed25519_verify(&pk, &msg, &tampered_sig));
        }
    }

    #[test]
    fn ed25519_rejects_non_canonical_scalars_and_invalid_points() {
        let seed_res = decode_hex_array::<32>(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        );
        assert!(seed_res.is_ok());
        let seed = seed_res.unwrap_or([0u8; 32]);
        let pk = ed25519_public_key(&seed);
        let sig = ed25519_sign(&seed, b"hello");
        assert!(ed25519_verify(&pk, b"hello", &sig));

        let mut bad_s = sig;
        bad_s[32..64].copy_from_slice(&L_BYTES);
        assert!(!ed25519_verify(&pk, b"hello", &bad_s));

        assert!(!ed25519_verify(&P_BYTES, b"hello", &sig));

        let mut bad_r = sig;
        bad_r[0..32].copy_from_slice(&P_BYTES);
        assert!(!ed25519_verify(&pk, b"hello", &bad_r));

        let mut zero_neg_sign = [0u8; 32];
        zero_neg_sign[0] = 1;
        zero_neg_sign[31] = 0x80;
        assert!(ExtPoint::decompress(&zero_neg_sign).is_none());

        let mut not_on_curve = [0u8; 32];
        not_on_curve[0] = 2;
        assert!(ExtPoint::decompress(&not_on_curve).is_none());

        let mut sqrt_m1_point = [0u8; 32];
        sqrt_m1_point[0] = 3;
        let _ = ExtPoint::decompress(&sqrt_m1_point);

        let mut exact_l = [0u8; 64];
        exact_l[0..32].copy_from_slice(&L_BYTES);
        assert_eq!(reduce_mod_l(&exact_l), [0u8; 32]);
    }
}
