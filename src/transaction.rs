use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
};
pub fn manifest(gif: &Path) -> PathBuf {
    gif.with_extension("capture.json")
}
pub fn pending(gif: &Path) -> PathBuf {
    gif.with_extension("pending.json")
}
pub struct Pending {
    gif: PathBuf,
    path: PathBuf,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.gif.exists() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
pub fn begin(gif: &Path) -> Result<Pending> {
    ensure!(!manifest(gif).exists(), "capture manifest already exists");
    let path = pending(gif);
    let mut stage = crate::storage::StagedFile::new(&path)?;
    crate::json_io::write(
        &mut stage.file,
        &json!({"schema":1,"state":"pending","gif":gif.file_name().map(|n|n.to_string_lossy().into_owned()),"pid":std::process::id(),"owner_created":crate::identity::process_stamp(std::process::id())?,"transaction_id":crate::identity::new_id()?}),
    )?;
    stage.file.flush()?;
    stage.publish(&path)?;
    Ok(Pending {
        gif: gif.to_path_buf(),
        path,
    })
}
pub fn complete(gif: &Path) -> Result<PathBuf> {
    let _gif_lease = crate::file_guard::Lease::input(gif)?;
    let gif_sha = crate::identity::sha256(gif)?;
    let data = crate::timeline::load_with_digests(gif, Some(&gif_sha), None)?
        .ok_or_else(|| anyhow::anyhow!("timeline missing; capture remains incomplete"))?;
    let timeline = crate::timeline::sidecar_path(gif);
    let target = manifest(gif);
    let value = json!({"schema":1,"state":"complete","dropped_events":data.dropped_events,"recording_warnings":data.warnings,"session_id":data.session_id,"asset_id":data.asset_id,"gif_sha256":gif_sha,"timeline_sha256":crate::identity::sha256(&timeline)?});
    let mut stage = crate::storage::StagedFile::new(&target)?;
    crate::json_io::write(&mut stage.file, &value)?;
    stage.file.flush()?;
    stage.publish(&target)?;
    if let Err(e) = std::fs::remove_file(pending(gif))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        crate::runtime::report("transaction.cleanup", &e.into());
    }
    Ok(target)
}
pub fn verify(gif: &Path) -> Result<()> {
    verify_with_digests(gif, None, None)
}
pub(crate) fn verify_with_digests(
    gif: &Path,
    gif_sha: Option<&str>,
    timeline_sha: Option<&str>,
) -> Result<()> {
    let p = manifest(gif);
    if !p.exists() {
        return Ok(());
    }
    let _lease = crate::file_guard::Lease::input(&p)?;
    ensure!(p.metadata()?.len() <= 8192, "manifest too large");
    let value: Value = crate::json_io::read(std::fs::File::open(&p)?)?;
    let actual_gif = match gif_sha {
        Some(s) => s.to_owned(),
        None => crate::identity::sha256(gif)?,
    };
    let actual_timeline = match timeline_sha {
        Some(s) => s.to_owned(),
        None => crate::identity::sha256(&crate::timeline::sidecar_path(gif))?,
    };
    ensure!(
        value["schema"] == 1
            && value["state"] == "complete"
            && value["gif_sha256"].as_str() == Some(actual_gif.as_str())
            && value["timeline_sha256"].as_str() == Some(actual_timeline.as_str()),
        "capture manifest content mismatch"
    );
    Ok(())
}
pub fn recover(gif: &Path) -> Result<Value> {
    let _lease = crate::file_guard::Lease::output(gif)?;
    let p = pending(gif);
    if manifest(gif).exists() {
        verify(gif)?;
        return Ok(json!({"state":"complete","manifest":manifest(gif)}));
    }
    ensure!(p.exists(), "no pending transaction for this GIF");
    let _pending_lease = crate::file_guard::Lease::input(&p)?;
    ensure!(p.metadata()?.len() <= 8192, "pending marker too large");
    let marker: Value = crate::json_io::read(std::fs::File::open(&p)?)?;
    ensure!(
        marker["schema"] == 1
            && marker["gif"] == json!(gif.file_name().map(|n| n.to_string_lossy().into_owned())),
        "pending marker mismatch"
    );
    let owner = marker["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| anyhow::anyhow!("invalid transaction owner PID"))?;
    let created = marker["owner_created"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("transaction owner creation time missing"))?;
    ensure!(
        owner != 0 || created == 0,
        "invalid transaction owner identity"
    );
    ensure!(
        crate::identity::process_stamp(owner)? != Some(created),
        "transaction owner is still active"
    );
    drop(_pending_lease);
    if !gif.exists() || !crate::timeline::sidecar_path(gif).exists() {
        return Ok(
            json!({"state":"incomplete","gif_present":gif.exists(),"timeline_present":crate::timeline::sidecar_path(gif).exists(),"pending":p,"note":"preserved files; missing frames/events cannot be invented"}),
        );
    }
    let manifest = complete(gif)?;
    Ok(json!({"state":"recovered","manifest":manifest}))
}

pub fn discover(root: &Path) -> Value {
    if !root.is_dir() {
        return json!({"error":"output root unavailable","pending":[]});
    }
    let mut pending = vec![];
    let mut scanned = 0usize;
    let mut truncated = false;
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if depth == 0 => return json!({"error":e.to_string(),"pending":[]}),
            Err(_) => continue,
        };
        for entry in entries {
            scanned += 1;
            if scanned > 512 {
                truncated = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if ft.is_dir() && !ft.is_symlink() {
                if depth < 1
                    && !name_str.starts_with('.')
                    && !name_str.ends_with(".framelet")
                {
                    queue.push_back((entry.path(), depth + 1));
                }
            } else if ft.is_file()
                && let Some(stem) = name_str.strip_suffix(".pending.json")
            {
                let path = entry.path();
                pending.push(json!({
                    "pending": path,
                    "gif": path.with_file_name(format!("{stem}.gif"))
                }));
                if pending.len() >= 16 {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated {
            break;
        }
    }
    json!({"pending":pending,"scan_limit":512,"truncated":truncated})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovers_pending_in_immediate_subdirectory() {
        let root = std::env::temp_dir().join(format!(
            "framelet-discover-{}",
            crate::identity::new_id().unwrap()
        ));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let gif = sub.join("demo.gif");
        let p = pending(&gif);
        std::fs::write(&p, b"{}").unwrap();
        let found = discover(&root);
        let list = found["pending"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(PathBuf::from(list[0]["pending"].as_str().unwrap()), p);
        assert_eq!(PathBuf::from(list[0]["gif"].as_str().unwrap()), gif);
        std::fs::remove_dir_all(root).unwrap();
    }
}
