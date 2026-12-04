//! Runtime envelope providers for online DNSSEC keys.

use super::{KeyStoreError, decrypt_with_key, encrypt_with_key};
use std::path::PathBuf;

/// Implementations authenticate ciphertext and keep the wrapping key outside
/// the DNSSEC key directory. This interface wraps exported software keys.
pub trait KeyEnvelopeProvider {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, KeyStoreError>;
    fn open(&self, ciphertext: &[u8]) -> Result<Vec<u8>, KeyStoreError>;
}

impl KeyEnvelopeProvider for [u8; 32] {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        encrypt_with_key(plaintext, self)
    }

    fn open(&self, ciphertext: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        decrypt_with_key(ciphertext, self)
    }
}

/// A dedicated local broker delegates wrapping to a managed KMS. It exchanges
/// one framed request per connection. The broker owns provider credentials.
pub(crate) struct ManagedProvider(pub PathBuf);

impl ManagedProvider {
    #[cfg(unix)]
    pub(crate) fn exchange(&self, operation: u8, input: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        use std::{
            fs,
            io::{Read, Write},
            os::unix::{
                fs::{FileTypeExt, PermissionsExt},
                net::UnixStream,
            },
            time::Duration,
        };

        const LIMIT: usize = 64 * 1024;
        if input.is_empty() || input.len() > LIMIT {
            return Err(KeyStoreError::Crypto);
        }
        let parent = self.0.parent().ok_or(KeyStoreError::Crypto)?;
        let directory = fs::symlink_metadata(parent)?;
        let socket = fs::symlink_metadata(&self.0)?;
        if !self.0.is_absolute()
            || !directory.is_dir()
            || directory.permissions().mode() & 0o022 != 0
            || !socket.file_type().is_socket()
            || socket.permissions().mode() & 0o007 != 0
        {
            return Err(KeyStoreError::Configuration(
                "DNSSEC broker requires a private socket in a protected absolute directory".into(),
            ));
        }
        let mut connection = UnixStream::connect(&self.0)?;
        let timeout = Some(Duration::from_secs(3));
        connection.set_read_timeout(timeout)?;
        connection.set_write_timeout(timeout)?;
        let mut frame = Vec::with_capacity(input.len() + 10);
        frame.extend_from_slice(b"ODKS\x01");
        frame.push(operation);
        frame.extend_from_slice(&(input.len() as u32).to_be_bytes());
        frame.extend_from_slice(input);
        connection.write_all(&frame)?;
        let mut header = [0; 5];
        connection.read_exact(&mut header)?;
        let length = u32::from_be_bytes(header[1..].try_into().expect("fixed frame")) as usize;
        if header[0] != 0 || length == 0 || length > LIMIT {
            return Err(KeyStoreError::Crypto);
        }
        let mut output = vec![0; length];
        connection.read_exact(&mut output)?;
        Ok(output)
    }

    #[cfg(not(unix))]
    pub(crate) fn exchange(&self, _operation: u8, _input: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        Err(KeyStoreError::Configuration(
            "DNSSEC broker requires Unix sockets".into(),
        ))
    }
}

impl KeyEnvelopeProvider for ManagedProvider {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        self.exchange(1, plaintext)
    }

    fn open(&self, ciphertext: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        self.exchange(2, ciphertext)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    #[test]
    fn broker_checks_socket_permissions_and_rejects_unsuccessful_frames() {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("broker.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let provider = ManagedProvider(path.clone());
        assert!(matches!(
            provider.open(b"fixture"),
            Err(KeyStoreError::Configuration(_))
        ));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 17];
            socket.read_exact(&mut request).unwrap();
            assert_eq!(&request[..10], b"ODKS\x01\x02\0\0\0\x07");
            assert_eq!(&request[10..], b"fixture");
            socket.write_all(&[1, 0, 0, 0, 0]).unwrap();
        });
        assert!(matches!(
            provider.open(b"fixture"),
            Err(KeyStoreError::Crypto)
        ));
        peer.join().unwrap();
    }
}
