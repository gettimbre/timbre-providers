//! `encraw` stream decryption: AES-128-CTR with an all-zero initial counter
//! block (12-byte zero nonce + big-endian block counter), seekable to any byte
//! offset so `read` can serve arbitrary ranges without buffering the file.

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};

type Ctr128 = ctr::Ctr128BE<Aes128>;

pub(crate) const KEY_LEN: usize = 16;

pub(crate) struct EncrawDecryptor {
    cipher: Ctr128,
}

impl EncrawDecryptor {
    /// Build a decryptor positioned at absolute plaintext offset `offset`.
    pub(crate) fn at_offset(key: &[u8; KEY_LEN], offset: u64) -> Self {
        let mut cipher = Ctr128::new(key.into(), &[0_u8; 16].into());
        cipher.seek(offset);
        Self { cipher }
    }

    pub(crate) fn apply(&mut self, buf: &mut [u8]) {
        self.cipher.apply_keystream(buf);
    }
}

pub(crate) fn parse_hex_key(hex: &str) -> Option<[u8; KEY_LEN]> {
    let raw = hex.trim().as_bytes();
    if raw.len() != KEY_LEN * 2 {
        return None;
    }
    let mut out = [0_u8; KEY_LEN];
    let (pairs, _) = raw.as_chunks::<2>();
    for (slot, &[hi, lo]) in out.iter_mut().zip(pairs) {
        *slot = (hex_val(hi)? << 4) | hex_val(lo)?;
    }
    Some(out)
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

    const KEY: [u8; 16] = *b"0123456789abcdef";

    fn plaintext(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| u8::try_from((i * 31 + 7) % 251).unwrap_or(0))
            .collect()
    }

    fn encrypt_all(data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        EncrawDecryptor::at_offset(&KEY, 0).apply(&mut out);
        out
    }

    #[test]
    fn keystream_layout_is_zero_iv_big_endian_block_counter() {
        let aes = Aes128::new(&KEY.into());
        let mut expected = Vec::new();
        for block_idx in 0_u128..3 {
            let mut block = GenericArray::from(block_idx.to_be_bytes());
            aes.encrypt_block(&mut block);
            expected.extend_from_slice(&block);
        }
        let mut zeros = vec![0_u8; 48];
        EncrawDecryptor::at_offset(&KEY, 0).apply(&mut zeros);
        assert_eq!(zeros, expected);
    }

    #[test]
    fn arbitrary_ranges_match_full_decrypt_across_block_boundaries() {
        let plain = plaintext(4_096 + 13);
        let cipher = encrypt_all(&plain);
        let total = plain.len();
        let starts = [0, 1, 15, 16, 17, 31, 32, 33, 255, 1_000, 4_095, 4_100];
        let lens = [1, 2, 15, 16, 17, 47, 300, 4_109];
        for &start in &starts {
            for &len in &lens {
                let end = (start + len).min(total);
                if start >= end {
                    continue;
                }
                let mut chunk = cipher.get(start..end).unwrap_or_default().to_vec();
                let offset = u64::try_from(start).unwrap_or(0);
                EncrawDecryptor::at_offset(&KEY, offset).apply(&mut chunk);
                assert_eq!(
                    Some(chunk.as_slice()),
                    plain.get(start..end),
                    "range {start}..{end}"
                );
            }
        }
    }

    #[test]
    fn piecewise_apply_keeps_counter_continuity() {
        let plain = plaintext(1_000);
        let cipher = encrypt_all(&plain);
        let mut dec = EncrawDecryptor::at_offset(&KEY, 5);
        let mut out = Vec::new();
        let mut pos = 5;
        for step in [3, 16, 1, 29, 100, 7] {
            let mut piece = cipher.get(pos..pos + step).unwrap_or_default().to_vec();
            dec.apply(&mut piece);
            out.extend_from_slice(&piece);
            pos += step;
        }
        assert_eq!(Some(out.as_slice()), plain.get(5..pos));
    }

    #[test]
    fn hex_key_parsing() {
        assert_eq!(parse_hex_key("30313233343536373839616263646566"), Some(KEY));
        assert_eq!(parse_hex_key("3031"), None);
        assert_eq!(parse_hex_key("zz313233343536373839616263646566"), None);
    }
}
