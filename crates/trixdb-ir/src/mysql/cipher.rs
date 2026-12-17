//! The modes of `block_encryption_mode` over the AES block cipher.

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};

/// The cipher of `block_encryption_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockMode {
    bits: usize,
    chaining: Chaining,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chaining {
    Ecb,
    Cbc,
    Cfb1,
    Cfb8,
    Cfb128,
    Ofb,
}

enum Cipher {
    A(aes::Aes128),
    B(aes::Aes192),
    C(aes::Aes256),
}

type Block = [u8; 16];

impl Cipher {
    fn new(key: &[u8]) -> Option<Self> {
        Some(match key.len() {
            16 => Self::A(aes::Aes128::new_from_slice(key).ok()?),
            24 => Self::B(aes::Aes192::new_from_slice(key).ok()?),
            _ => Self::C(aes::Aes256::new_from_slice(key).ok()?),
        })
    }

    fn run(&self, input: &Block, encrypt: bool) -> Block {
        let mut block = GenericArray::clone_from_slice(input);
        match (self, encrypt) {
            (Self::A(c), true) => c.encrypt_block(&mut block),
            (Self::B(c), true) => c.encrypt_block(&mut block),
            (Self::C(c), true) => c.encrypt_block(&mut block),
            (Self::A(c), false) => c.decrypt_block(&mut block),
            (Self::B(c), false) => c.decrypt_block(&mut block),
            (Self::C(c), false) => c.decrypt_block(&mut block),
        }
        block.into()
    }
}

fn xor(a: &mut Block, b: &Block) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

impl BlockMode {
    pub const DEFAULT: Self = Self {
        bits: 128,
        chaining: Chaining::Ecb,
    };

    /// Read `aes-<bits>-<mode>`.
    pub fn parse(text: &str) -> Option<Self> {
        let lower = text.to_ascii_lowercase();
        let (bits, chaining) = lower.strip_prefix("aes-")?.split_once('-')?;
        Some(Self {
            bits: match bits {
                "128" => 128,
                "192" => 192,
                "256" => 256,
                _ => return None,
            },
            chaining: match chaining {
                "ecb" => Chaining::Ecb,
                "cbc" => Chaining::Cbc,
                "cfb1" => Chaining::Cfb1,
                "cfb8" => Chaining::Cfb8,
                "cfb128" => Chaining::Cfb128,
                "ofb" => Chaining::Ofb,
                _ => return None,
            },
        })
    }

    pub(super) fn takes_vector(self) -> bool {
        self.chaining != Chaining::Ecb
    }

    pub(super) fn key_bytes(self) -> usize {
        self.bits / 8
    }

    /// The bytes of a password laid over each other until they fit.
    pub(super) fn folded_key(self, key: &[u8]) -> Vec<u8> {
        let mut folded = vec![0; self.key_bytes()];
        let len = folded.len();
        for (at, byte) in key.iter().enumerate() {
            folded[at % len] ^= byte;
        }
        folded
    }

    /// Encrypt or decrypt; `None` when the padding of a decrypted text is bad.
    pub(super) fn run(
        self,
        text: &[u8],
        key: &[u8],
        iv: &[u8],
        encrypt: bool,
    ) -> Option<Vec<u8>> {
        let cipher = Cipher::new(key)?;
        let chain = iv
            .get(..16)
            .and_then(|iv| iv.try_into().ok())
            .unwrap_or([0; 16]);
        match self.chaining {
            Chaining::Ecb | Chaining::Cbc => self.blocks(&cipher, text, chain, encrypt),
            _ => Some(self.stream(&cipher, text, chain, encrypt)),
        }
    }

    fn blocks(
        self,
        cipher: &Cipher,
        text: &[u8],
        mut chain: Block,
        encrypt: bool,
    ) -> Option<Vec<u8>> {
        let chained = self.chaining == Chaining::Cbc;
        let mut input = text.to_vec();
        if encrypt {
            let padding = 16 - input.len() % 16;
            input.extend(std::iter::repeat_n(padding as u8, padding));
        } else if input.is_empty() || !input.len().is_multiple_of(16) {
            return None;
        }
        let mut out = Vec::with_capacity(input.len());
        for chunk in input.chunks_exact(16) {
            let mut unit: Block = chunk.try_into().ok()?;
            if chained && encrypt {
                xor(&mut unit, &chain);
            }
            let mut done = cipher.run(&unit, encrypt);
            if chained {
                if encrypt {
                    chain = done;
                } else {
                    xor(&mut done, &chain);
                    chain = unit;
                }
            }
            out.extend(done);
        }
        if !encrypt {
            let padding = usize::from(*out.last()?);
            let body = out.len().checked_sub(padding)?;
            if !(1..=16).contains(&padding)
                || out[body..].iter().any(|byte| usize::from(*byte) != padding)
            {
                return None;
            }
            out.truncate(body);
        }
        Some(out)
    }

    fn stream(self, cipher: &Cipher, text: &[u8], mut chain: Block, encrypt: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        match self.chaining {
            Chaining::Cfb8 => {
                for byte in text {
                    let done = byte ^ cipher.run(&chain, true)[0];
                    chain.rotate_left(1);
                    chain[15] = if encrypt { done } else { *byte };
                    out.push(done);
                }
            }
            Chaining::Cfb1 => {
                for byte in text {
                    let mut done = 0u8;
                    for bit in (0..8).rev() {
                        let input = byte >> bit & 1;
                        let output = input ^ cipher.run(&chain, true)[0] >> 7;
                        done = done << 1 | output;
                        let feedback = if encrypt { output } else { input };
                        let shifted = u128::from_be_bytes(chain) << 1 | u128::from(feedback);
                        chain = shifted.to_be_bytes();
                    }
                    out.push(done);
                }
            }
            _ => {
                for chunk in text.chunks(16) {
                    let stream = cipher.run(&chain, true);
                    let done: Vec<u8> = chunk.iter().zip(stream).map(|(a, b)| a ^ b).collect();
                    let next: &[u8] = if self.chaining == Chaining::Ofb {
                        &stream
                    } else if encrypt {
                        &done
                    } else {
                        chunk
                    };
                    if next.len() == 16 {
                        chain.copy_from_slice(next);
                    }
                    out.extend(&done);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_inverts_itself() {
        for mode in ["ecb", "cbc", "cfb1", "cfb8", "cfb128", "ofb"] {
            for bits in [128, 192, 256] {
                let mode = BlockMode::parse(&format!("aes-{bits}-{mode}")).unwrap();
                let key = mode.folded_key(b"a key");
                for len in [0, 1, 15, 16, 33] {
                    let text = vec![b'x'; len];
                    let hidden = mode.run(&text, &key, &[7; 16], true).unwrap();
                    assert_eq!(mode.run(&hidden, &key, &[7; 16], false).unwrap(), text);
                }
            }
        }
        assert!(BlockMode::parse("des-ecb").is_none());
    }
}
