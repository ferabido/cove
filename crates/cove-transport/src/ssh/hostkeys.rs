//! Host keys of the SSH server: generated on the first start, loaded on every later one.
//!
//! The keys live in the SSH directory of the data directory (`<data>/ssh`), in OpenSSH's private key
//! format, one file per algorithm: `ssh_host_ed25519_key` always, `ssh_host_rsa_key` when RSA is switched
//! on. A private key is created with mode 0600 (written to a temporary file, then renamed, so a crash
//! leaves no half-written key) and a `.pub` file next to it for convenience. A private key readable by
//! group or others is refused, like OpenSSH does: the operator has to look at it.

use std::convert::Infallible;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rand_core::{TryCryptoRng, TryRng};
use russh::keys::ssh_key::{Algorithm, HashAlg, LineEnding, PrivateKey};

/// File name of the Ed25519 host key.
pub const ED25519_FILE: &str = "ssh_host_ed25519_key";
/// File name of the RSA host key.
pub const RSA_FILE: &str = "ssh_host_rsa_key";

/// Why the host keys could not be loaded or created.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HostKeyError {
    /// A file or directory could not be read or written.
    #[error("{what} {}", path.display())]
    Io {
        /// What was attempted.
        what: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// The file exists but is not a usable private key.
    #[error("{} is not a usable host key: {reason}", path.display())]
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// The private key file can be read by others.
    #[error("{} is accessible by group or others (mode {mode:04o}); run `chmod 600` on it", path.display())]
    Permissions {
        /// The file.
        path: PathBuf,
        /// Its mode.
        mode: u32,
    },
    /// A key could not be generated.
    #[error("cannot generate a {algorithm} host key: {reason}")]
    Generate {
        /// The algorithm.
        algorithm: &'static str,
        /// The cause.
        reason: String,
    },
}

/// The host keys of one server, in preference order.
#[derive(Debug)]
pub struct HostKeys {
    keys: Vec<PrivateKey>,
}

impl HostKeys {
    /// The private keys, for the server configuration.
    pub fn keys(&self) -> &[PrivateKey] {
        &self.keys
    }

    /// `SHA256:...` fingerprints of the public halves, as `ssh-keygen -l` prints them.
    pub fn fingerprints(&self) -> Vec<String> {
        self.keys
            .iter()
            .map(|key| key.fingerprint(HashAlg::Sha256).to_string())
            .collect()
    }

    /// Loads the host keys from `dir`, creating the directory and every missing key. `rsa` adds the RSA
    /// key; an RSA key file left over from an earlier run is ignored when it is off.
    pub fn load_or_create(dir: &Path, rsa: bool) -> Result<HostKeys, HostKeyError> {
        create_dir(dir)?;
        let mut keys = vec![load_or_create_one(dir, ED25519_FILE, Algorithm::Ed25519)?];
        if rsa {
            keys.push(load_or_create_one(dir, RSA_FILE, Algorithm::Rsa { hash: None })?);
        }
        Ok(HostKeys { keys })
    }
}

fn io_err(what: &'static str, path: &Path) -> impl FnOnce(io::Error) -> HostKeyError {
    let path = path.to_owned();
    move |source| HostKeyError::Io { what, path, source }
}

fn create_dir(dir: &Path) -> Result<(), HostKeyError> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(io_err("cannot create the SSH key directory", dir))
}

fn load_or_create_one(dir: &Path, file: &str, algorithm: Algorithm) -> Result<PrivateKey, HostKeyError> {
    let path = dir.join(file);
    match fs::symlink_metadata(&path) {
        Ok(_) => load(&path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => create(&path, algorithm),
        Err(e) => Err(io_err("cannot read the host key", &path)(e)),
    }
}

fn load(path: &Path) -> Result<PrivateKey, HostKeyError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(path).map_err(io_err("cannot read the host key", path))?;
        let mode = meta.permissions().mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Err(HostKeyError::Permissions {
                path: path.to_owned(),
                mode,
            });
        }
    }
    let text = fs::read_to_string(path).map_err(io_err("cannot read the host key", path))?;
    let key = PrivateKey::from_openssh(text.as_bytes()).map_err(|e| HostKeyError::Invalid {
        path: path.to_owned(),
        reason: e.to_string(),
    })?;
    if key.is_encrypted() {
        return Err(HostKeyError::Invalid {
            path: path.to_owned(),
            reason: "the key is protected by a passphrase".to_owned(),
        });
    }
    Ok(key)
}

fn create(path: &Path, algorithm: Algorithm) -> Result<PrivateKey, HostKeyError> {
    let name = algorithm.to_string();
    let algorithm_label: &'static str = if matches!(algorithm, Algorithm::Ed25519) {
        "Ed25519"
    } else {
        "RSA"
    };
    let key = PrivateKey::random(&mut OsRng, algorithm).map_err(|e| HostKeyError::Generate {
        algorithm: algorithm_label,
        reason: e.to_string(),
    })?;
    let private = key
        .to_openssh(LineEnding::LF)
        .map_err(|e| HostKeyError::Generate {
            algorithm: algorithm_label,
            reason: e.to_string(),
        })?;
    write_new(path, private.as_bytes(), 0o600)?;
    // The public half is for people (`ssh-keyscan` shows it as well); a failure to write it is no reason to
    // stop the server.
    if let Ok(public) = key.public_key().to_openssh() {
        let mut pub_path = path.as_os_str().to_owned();
        pub_path.push(".pub");
        let pub_path = PathBuf::from(pub_path);
        if let Err(e) = write_new(&pub_path, format!("{public}\n").as_bytes(), 0o644) {
            tracing::warn!(error = %e, "cannot write the public host key file");
        }
    }
    tracing::info!(
        algorithm = %name,
        fingerprint = %key.fingerprint(HashAlg::Sha256),
        path = %path.display(),
        "generated an SSH host key"
    );
    Ok(key)
}

/// Writes `data` to `path` with `mode`, through a temporary file in the same directory and a rename.
fn write_new(path: &Path, data: &[u8], mode: u32) -> Result<(), HostKeyError> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(source) = result {
        let _ = fs::remove_file(&tmp);
        return Err(HostKeyError::Io {
            what: "cannot write the host key",
            path: path.to_owned(),
            source,
        });
    }
    Ok(())
}

/// The operating system's random number generator, as the `rand_core` 0.10 traits the key types want.
///
/// A failing system generator is not recoverable (nothing secret can be made without it), so it panics,
/// like the standard library does for its hash seeds.
struct OsRng;

impl TryRng for OsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut bytes = [0u8; 4];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut bytes = [0u8; 8];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        getrandom::fill(dst).expect("the system random number generator failed");
        Ok(())
    }
}

impl TryCryptoRng for OsRng {}
