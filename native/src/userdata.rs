use anyhow::{Result, ensure};
use std::path::{Component, Path};
pub fn path(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    let relative = name
        .strip_prefix("/userdata/")
        .ok_or_else(|| anyhow::anyhow!("userdata path must begin /userdata/"))?;
    ensure!(
        Path::new(relative)
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        "unsafe userdata path"
    );
    Ok(root.join("userdata").join(relative))
}
pub fn put(root: &Path, name: &str, bytes: &[u8], mtime: f64) -> Result<()> {
    let p = path(root, name)?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    let f = std::fs::File::create(p)?;
    use std::io::Write;
    (&f).write_all(bytes)?;
    if mtime >= 0. {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(mtime as u64);
        f.set_times(std::fs::FileTimes::new().set_modified(t))?;
    }
    Ok(())
}
pub fn delete(root: &Path, name: &str) -> Result<()> {
    match std::fs::remove_file(path(root, name)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
