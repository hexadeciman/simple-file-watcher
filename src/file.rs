use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, watch},
};

pub type Snapshot = Result<Arc<str>, Arc<str>>;

pub async fn read(path: &Path, limit: u64) -> Snapshot {
    async {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > limit {
            return Err(format!("JSON file exceeds {limit} bytes."));
        }
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        serde_json::from_str::<serde_json::Value>(text).map_err(|e| e.to_string())?;
        Ok(Arc::from(text))
    }
    .await
    .map_err(Arc::from)
}

pub struct FileWatch {
    _watcher: notify::RecommendedWatcher,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn start(
    path: PathBuf,
    limit: u64,
    updates: watch::Sender<Snapshot>,
) -> anyhow::Result<FileWatch> {
    let (tx, mut rx) = mpsc::channel(1);
    let target = path.clone();
    let mut watcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(event)
                if matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_)
                        | EventKind::Any
                ) && (event.paths.is_empty() || event.paths.iter().any(|p| p == &target)) =>
            {
                let _ = tx.try_send(());
            }
            Err(_) => {
                tracing::warn!("File watcher reported an error");
                let _ = tx.try_send(());
            }
            _ => {}
        })?;
    // Watch the directory: vitals.sh replaces the file with an atomic rename.
    watcher.watch(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("Missing parent directory"))?,
        RecursiveMode::NonRecursive,
    )?;
    let task = tokio::spawn(async move {
        while rx.recv().await.is_some() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            while rx.try_recv().is_ok() {}
            let _ = updates.send_replace(read(&path, limit).await);
        }
    });
    Ok(FileWatch {
        _watcher: watcher,
        task,
    })
}
