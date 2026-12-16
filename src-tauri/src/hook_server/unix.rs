use crate::tr;
use std::{
    fs,
    os::unix::{
        fs::FileTypeExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
};

pub(super) const ENDPOINT_NAME: &str = "agent-cat.sock";

pub(super) fn connect(path: &Path) -> Result<UnixStream, String> {
    UnixStream::connect(path).map_err(|error| error.to_string())
}

pub(super) fn bind(path: &Path) -> Result<UnixListener, String> {
    if path.exists() {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            tr!(
                "Failed to inspect the existing socket: {error}",
                error = error
            )
        })?;
        if !metadata.file_type().is_socket() {
            return Err(tr!(
                "{path} already exists and is not a Unix socket",
                path = path.display()
            ));
        }
        fs::remove_file(path)
            .map_err(|error| tr!("Failed to remove the old socket: {error}", error = error))?;
    }
    UnixListener::bind(path).map_err(|error| {
        tr!(
            "Failed to bind {path}: {error}",
            path = path.display(),
            error = error
        )
    })
}

pub(super) fn remove_owned_endpoint(path: &Path) {
    let is_socket = fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_socket())
        .unwrap_or(false);
    if is_socket {
        let _ = fs::remove_file(path);
    }
}
