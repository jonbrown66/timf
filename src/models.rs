use std::path::{Path, PathBuf};

/// Relative model paths are resolved next to the executable first, so a
/// packaged build works regardless of the shortcut's working directory.
pub fn resolve(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if let Some(directory) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let candidate = directory.join(path);
        if candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}
