pub mod client;
pub mod connection;
pub mod serial;
#[cfg(test)]
pub(crate) mod fake_console;
#[cfg(test)]
pub(crate) mod fake_server;
pub mod jump_host;
pub mod jump_host_parser;
pub mod jump_chain;

#[cfg(test)]
mod jump_host_tests;

pub use client::SshClient;
pub use connection::ConnectionClient;
pub use serial::SerialClient;

use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKeyWithHashAlg};
use russh::{cipher, kex, mac};
use std::borrow::Cow;

/// Bound on one send or disconnect, and on a console going quiet.
pub(crate) const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One SSH await with a bound, failing with an error that says what on which
/// host was being done.
pub(crate) async fn bounded<T, E>(
    limit: std::time::Duration,
    what: &str,
    op: impl std::future::Future<Output = Result<T, E>>,
) -> anyhow::Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    use anyhow::Context;
    tokio::time::timeout(limit, op)
        .await
        .map_err(|_| anyhow::anyhow!("{} timed out after {:?}", what, limit))?
        .with_context(|| format!("{} failed", what))
}

/// The client configuration for every SSH login, switches and jump hosts alike.
///
/// Old switches depend on the legacy entries, so the lists are spelled out
/// rather than left to russh's defaults, which drop algorithms between releases
/// (0.67 dropped the SHA-1 MACs).
pub(crate) fn client_config() -> russh::client::Config {
    let mut config = russh::client::Config::default();
    config.preferred.kex = Cow::Borrowed(&[
        kex::CURVE25519,
        kex::DH_G14_SHA256,
        kex::DH_G14_SHA1,
        kex::DH_G16_SHA512,
    ]);
    config.preferred.key = Cow::Borrowed(&[
        Algorithm::Ed25519,
        Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 },
        Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 },
        Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
        Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
        Algorithm::Rsa { hash: None }, // ssh-rsa
    ]);
    config.preferred.cipher = Cow::Borrowed(&[
        cipher::CHACHA20_POLY1305,
        cipher::AES_256_GCM,
        cipher::AES_256_CTR,
        cipher::AES_192_CTR,
        cipher::AES_128_CTR,
    ]);
    config.preferred.mac = Cow::Borrowed(&[
        mac::HMAC_SHA512_ETM,
        mac::HMAC_SHA256_ETM,
        mac::HMAC_SHA512,
        mac::HMAC_SHA256,
        mac::HMAC_SHA1_ETM,
        mac::HMAC_SHA1,
    ]);
    config
}

/// Read an unencrypted private key from `path` (`~` allowed).
///
/// An RSA key signs with rsa-sha2-512 if the file is in OpenSSH format and with
/// rsa-sha2-256 if it is PEM, whatever the server says it supports.
pub(crate) fn load_key(path: &str) -> anyhow::Result<PrivateKeyWithHashAlg> {
    let text = std::fs::read_to_string(expand_tilde(path).as_ref())?;
    let key = russh::keys::decode_secret_key(&text, None)?;
    let hash = if text.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        HashAlg::Sha512
    } else {
        HashAlg::Sha256
    };
    Ok(PrivateKeyWithHashAlg::new(std::sync::Arc::new(key), Some(hash)))
}

/// Expand tilde (~) in paths to the user's home directory.
///
/// Supports:
/// - `~/path` -> `/home/user/path`
/// - `~` -> `/home/user`
/// - Other paths are returned unchanged
///
/// Returns the original path if home directory cannot be determined.
pub fn expand_tilde(path: &str) -> Cow<'_, str> {
    if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return Cow::Owned(home.to_string_lossy().into_owned());
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return Cow::Owned(format!("{}/{}", home.to_string_lossy(), rest));
        }
    }
    Cow::Borrowed(path)
}

/// Remove "-- MORE --" pager prompt line(s) from an accumulated output buffer
/// after they've been answered with SPACE.
///
/// Without this, the stale marker stays in the buffer and keeps matching the
/// pager regex on every subsequent read, so the read loop spins forever sending
/// SPACE and never gets to detect the real command prompt. In the field this
/// showed up as a 60s "Timeout waiting for prompt" that failed the whole apply
/// (Aruba 2530 where `no page` didn't suppress paging). Page CONTENT before the
/// marker is preserved; only the pager prompt line itself is removed.
///
/// Returns true if at least one pager prompt was found and removed.
pub(crate) fn strip_pager_prompt(output: &mut Vec<u8>) -> bool {
    // Match "-- MORE --" (with flexible spacing) and consume the rest of that
    // line (", next page: Space, ..."). Operates on raw bytes so byte offsets
    // stay correct even with interleaved ANSI escape sequences.
    let re = regex::bytes::Regex::new(r"--\s*MORE\s*--[^\r\n]*").unwrap();
    if !re.is_match(output) {
        return false;
    }
    *output = re.replace_all(output, &b""[..]).into_owned();
    true
}

/// A shell prompt at the end of a line, e.g. `switch# ` or `switch(config)# `.
pub(crate) static END_PROMPT_REGEX: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[\w-]{2,}\s*(\([^\)]+\))?\s*[>#]\s*$").unwrap());

/// ANSI escape sequences, which a console wraps around its output.
pub(crate) static ANSI_ESCAPE_REGEX: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap());

#[cfg(test)]
mod tests {
    use super::*;

    fn key_file(text: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        file
    }

    fn hash_for(text: &str) -> Option<HashAlg> {
        load_key(key_file(text).path().to_str().unwrap()).unwrap().hash_alg()
    }

    #[test]
    fn the_rsa_signature_hash_follows_the_key_file_format() {
        use russh::keys::ssh_key::{private::RsaKeypair, LineEnding, PrivateKey};

        let key = PrivateKey::from(RsaKeypair::random(&mut rand::rng(), 2048).unwrap());
        let mut pem = Vec::new();
        russh::keys::encode_pkcs8_pem(&key, &mut pem).unwrap();

        assert_eq!(hash_for(&key.to_openssh(LineEnding::LF).unwrap()), Some(HashAlg::Sha512));
        assert_eq!(hash_for(&String::from_utf8(pem).unwrap()), Some(HashAlg::Sha256));
    }

    #[test]
    fn a_non_rsa_key_has_no_signature_hash() {
        use russh::keys::ssh_key::{LineEnding, PrivateKey};

        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();

        assert_eq!(hash_for(&key.to_openssh(LineEnding::LF).unwrap()), None);
    }

    #[test]
    fn test_expand_tilde_with_path() {
        let expanded = expand_tilde("~/.ssh/id_ed25519");
        // Should start with home directory (not ~)
        assert!(!expanded.starts_with('~'));
        assert!(expanded.ends_with("/.ssh/id_ed25519"));
    }

    #[test]
    fn test_expand_tilde_alone() {
        let expanded = expand_tilde("~");
        assert!(!expanded.starts_with('~'));
        assert!(!expanded.is_empty());
    }

    #[test]
    fn test_expand_tilde_absolute_path_unchanged() {
        let path = "/etc/ssh/keys";
        let expanded = expand_tilde(path);
        assert_eq!(expanded, path);
    }

    #[test]
    fn test_expand_tilde_relative_path_unchanged() {
        let path = "relative/path";
        let expanded = expand_tilde(path);
        assert_eq!(expanded, path);
    }

    #[test]
    fn test_expand_tilde_not_at_start_unchanged() {
        let path = "/some/~path";
        let expanded = expand_tilde(path);
        assert_eq!(expanded, path);
    }

    #[test]
    fn test_strip_pager_prompt_removes_marker_keeps_content() {
        // Content of a page followed by the Aruba pager prompt line. After we
        // answer with SPACE, the marker must be removed so it is not re-detected
        // (which previously caused an endless SPACE loop -> 60s timeout).
        let mut buf = b"hostname \"SW1\"\r\nvlan 10\r\n-- MORE --, next page: Space, next line: Enter, quit: Control-C".to_vec();
        let stripped = strip_pager_prompt(&mut buf);
        assert!(stripped, "should report a pager prompt was stripped");
        let text = String::from_utf8_lossy(&buf);
        assert!(text.contains("hostname \"SW1\""), "page content must be kept");
        assert!(text.contains("vlan 10"), "page content must be kept");
        assert!(!text.contains("MORE"), "pager marker must be gone: {text:?}");
    }

    #[test]
    fn test_strip_pager_prompt_no_marker_is_noop() {
        let mut buf = b"vlan 20\r\nSW1# ".to_vec();
        let before = buf.clone();
        let stripped = strip_pager_prompt(&mut buf);
        assert!(!stripped, "no pager prompt present");
        assert_eq!(buf, before, "buffer must be untouched when no marker");
    }

    #[test]
    fn test_strip_pager_prompt_removes_all_stale_markers() {
        // Two accumulated markers (a stale one plus the current one) must both go.
        let mut buf = b"page1\r\n-- MORE --\r\npage2\r\n-- MORE --, next page: Space".to_vec();
        assert!(strip_pager_prompt(&mut buf));
        let text = String::from_utf8_lossy(&buf);
        assert!(!text.contains("MORE"), "all markers gone: {text:?}");
        assert!(text.contains("page1") && text.contains("page2"), "content kept");
    }
}
