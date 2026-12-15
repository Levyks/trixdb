//! Password verifiers of database users.
//!
//! A password is never stored. Each protocol proves knowledge of it in its own
//! way and none of those secrets can be turned into another, so all of them
//! are derived when the password is set.

use std::fmt;

use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use trixdb_core::DbError;

/// PBKDF2 rounds of the Oracle 12c verifier, as the wire handshake announces.
const ROUNDS_12C: u32 = 4096;
const META_PASSWORD: u8 = 0x1E;

/// A password in transit to its verifiers. It never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub(crate) fn new(text: String) -> Self {
        Self(text)
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

/// What a server needs to check one user's password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordVerifiers {
    /// Oracle 11g: `SHA1(password || salt)` followed by four zero bytes.
    pub salt_11g: [u8; 16],
    pub hash_11g: [u8; 24],
    /// Oracle 12c: PBKDF2-SHA512 of the password.
    pub salt_12c: [u8; 16],
    pub rounds_12c: u32,
    key_12c: [[u8; 32]; 2],
    /// MySQL `mysql_native_password`: `SHA1(SHA1(password))`, unsalted by
    /// the protocol's design.
    pub mysql_native: [u8; 20],
    /// MySQL `caching_sha2_password` fast path: `SHA256(SHA256(password))`,
    /// also unsalted.
    pub mysql_sha2: [u8; 32],
}

impl fmt::Debug for PasswordVerifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordVerifiers(..)")
    }
}

impl PasswordVerifiers {
    pub(crate) fn derive(password: &Password) -> Self {
        let mut salt_11g = [0; 16];
        let mut salt_12c = [0; 16];
        rand::thread_rng().fill_bytes(&mut salt_11g);
        rand::thread_rng().fill_bytes(&mut salt_12c);
        let password = password.0.as_bytes();
        let mut hash_11g = [0; 24];
        hash_11g[..20].copy_from_slice(
            &Sha1::new()
                .chain_update(password)
                .chain_update(salt_11g)
                .finalize(),
        );
        Self {
            salt_11g,
            hash_11g,
            salt_12c,
            rounds_12c: ROUNDS_12C,
            key_12c: key_12c(password, &salt_12c, ROUNDS_12C),
            mysql_native: native_password_stored(password),
            mysql_sha2: Sha256::digest(Sha256::digest(password)).into(),
        }
    }

    /// The 64-byte PBKDF2 key of the Oracle 12c verifier.
    pub fn key_12c(&self) -> [u8; 64] {
        let mut key = [0; 64];
        key.copy_from_slice(self.key_12c.as_flattened());
        key
    }

    /// Whether `scramble` answers the MySQL `mysql_native_password` challenge
    /// `salt` for the password these were derived from.
    pub fn matches_mysql_native(&self, salt: &[u8], scramble: &[u8]) -> bool {
        native_password_matches(&self.mysql_native, salt, scramble)
    }

    /// Whether `password` is the one these were derived from.
    pub fn matches(&self, password: &str) -> bool {
        let key = key_12c(password.as_bytes(), &self.salt_12c, self.rounds_12c);
        // Compare every byte so the time taken says nothing about a prefix.
        key.as_flattened()
            .iter()
            .zip(self.key_12c.as_flattened())
            .fold(0, |different, (a, b)| different | (a ^ b))
            == 0
    }
}

/// Whether `scramble` proves knowledge of the password whose double SHA-1 is
/// `stored`: `scramble = SHA1(pw) XOR SHA1(salt || SHA1(SHA1(pw)))`.
pub(crate) fn native_password_matches(stored: &[u8; 20], salt: &[u8], scramble: &[u8]) -> bool {
    if scramble.len() != 20 {
        return false;
    }
    let mask = Sha1::new().chain_update(salt).chain_update(stored).finalize();
    let stage1: Vec<u8> = scramble.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect();
    let check: [u8; 20] = Sha1::digest(&stage1).into();
    // Compare every byte so the time taken says nothing about a prefix.
    check.iter().zip(stored).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

/// `SHA1(SHA1(password))`, the stored form `mysql_native_password` checks.
pub(crate) fn native_password_stored(password: &[u8]) -> [u8; 20] {
    Sha1::digest(Sha1::digest(password)).into()
}

/// Version of a stored verifier record: the SHA-256 of its exact bytes. Every
/// derivation draws fresh salts, so each password change yields a new one.
pub(crate) fn credential_version(record: &[u8]) -> [u8; 32] {
    Sha256::digest(record).into()
}

fn key_12c(password: &[u8], salt: &[u8], rounds: u32) -> [[u8; 32]; 2] {
    let salt = [salt, b"AUTH_PBKDF2_SPEEDY_KEY"].concat();
    let mut key = [[0; 32]; 2];
    pbkdf2_hmac::<Sha512>(password, &salt, rounds, key.as_flattened_mut());
    key
}

/// Catalog key of the verifiers of the user with this id.
pub(crate) fn password_key(user: u64) -> Vec<u8> {
    let mut key = vec![META_PASSWORD];
    key.extend_from_slice(&user.to_be_bytes());
    key
}

pub(crate) fn encode_verifiers(verifiers: &PasswordVerifiers) -> Result<Vec<u8>, DbError> {
    postcard::to_allocvec(verifiers).map_err(|e| DbError::Internal(e.to_string()))
}

pub(crate) fn decode_verifiers(bytes: &[u8]) -> Result<PasswordVerifiers, DbError> {
    postcard::from_bytes(bytes).map_err(|e| DbError::Internal(e.to_string()))
}
