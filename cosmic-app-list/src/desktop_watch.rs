// SPDX-License-Identifier: GPL-3.0-only
//! Watches the applications directories, so that a button follows its desktop entry. An entry
//! rewritten in place keeps its id - a QVirt machine renamed under its open screen window - and
//! nothing but reading the file again shows the new name and icon.

use std::{
    any::TypeId,
    path::{Path, PathBuf},
    time::Duration,
};

use cosmic::{
    desktop::fde,
    iced::{Subscription, stream},
};
use futures::{SinkExt, Stream, StreamExt, channel::mpsc};
use notify::{
    EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{AccessKind, AccessMode},
};
use tokio::time::{Instant, timeout_at};

/// Quiet time after the last change before the entries are read again: a package upgrade
/// writes hundreds of files, and they cost one reading, not hundreds.
const SETTLE: Duration = Duration::from_millis(500);

/// The longest a reading waits for the changes to settle.
const MAX_DELAY: Duration = Duration::from_secs(3);

/// Something under an applications directory changed.
#[derive(Debug, Clone, Copy)]
pub struct DesktopEntriesChanged;

pub fn desktop_entries_subscription() -> Subscription<DesktopEntriesChanged> {
    // The key is the identity of the subscription and must not be shared with another one.
    Subscription::run_with(TypeId::of::<DesktopEntriesChanged>(), |_| {
        changes(fde::default_paths().collect())
    })
}

/// One item per settled burst of changes under `dirs`.
fn changes(dirs: Vec<PathBuf>) -> impl Stream<Item = DesktopEntriesChanged> {
    stream::channel(1, async move |mut output| {
        let (tx, mut events) = mpsc::unbounded();
        let watcher = RecommendedWatcher::new(
            move |event| {
                let _ = tx.unbounded_send(event);
            },
            notify::Config::default(),
        );
        let mut watch = match watcher {
            Ok(watcher) => Watch::new(watcher, dirs),
            Err(err) => {
                tracing::warn!(?err, "desktop entries are not watched");
                return;
            }
        };

        while let Some(event) = events.next().await {
            if !watch.handle(event) {
                continue;
            }
            let latest = Instant::now() + MAX_DELAY;
            let mut deadline = Instant::now() + SETTLE;
            while let Ok(Some(event)) = timeout_at(deadline.min(latest), events.next()).await {
                if watch.handle(event) {
                    deadline = Instant::now() + SETTLE;
                }
            }
            if output.send(DesktopEntriesChanged).await.is_err() {
                return;
            }
        }
    })
}

struct Watch {
    watcher: RecommendedWatcher,
    /// The applications directories the specification names, existing or not.
    dirs: Vec<PathBuf>,
    /// The applications directories that exist, watched with their subdirectories.
    watched: Vec<PathBuf>,
    /// The nearest existing ancestor of each applications directory that does not exist,
    /// watched alone until the directory appears: `~/.local/share/applications` is often made
    /// by the first program that writes an entry there, after the panel started.
    waiting: Vec<PathBuf>,
}

impl Watch {
    fn new(watcher: RecommendedWatcher, dirs: Vec<PathBuf>) -> Self {
        let mut unique = Vec::new();
        for dir in dirs {
            if !unique.contains(&dir) {
                unique.push(dir);
            }
        }
        let mut watch = Self {
            watcher,
            dirs: unique,
            watched: Vec::new(),
            waiting: Vec::new(),
        };
        watch.reconcile();
        watch
    }

    /// Whether the event changes the entries. An event on the way to an applications directory
    /// moves the watches first.
    fn handle(&mut self, event: notify::Result<notify::Event>) -> bool {
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                tracing::warn!(?err, "desktop entries watch");
                return false;
            }
        };
        if event.need_rescan() {
            self.reconcile();
            return true;
        }
        // Opening or reading a file changes nothing, and the applet's own reading of the
        // entries would otherwise wake it again.
        if matches!(event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
        {
            return false;
        }
        let on_the_way = event
            .paths
            .iter()
            .any(|path| self.dirs.iter().any(|dir| dir.starts_with(path)));
        let moved = on_the_way && self.reconcile();
        moved
            || event
                .paths
                .iter()
                .any(|path| self.watched.iter().any(|dir| path.starts_with(dir)))
    }

    /// Watches what exists and waits for what does not. Returns whether an applications
    /// directory came or went: entries may already sit in one that has just appeared.
    fn reconcile(&mut self) -> bool {
        let before = self.watched.clone();
        // A directory made while the watches were moving raised no event, so the layout is
        // taken again until it holds still.
        loop {
            let (watched, waiting) = self.layout();
            if watched == self.watched && waiting == self.waiting {
                break;
            }
            let was = std::mem::replace(&mut self.watched, watched);
            self.rewatch(&was, &self.watched.clone(), RecursiveMode::Recursive);
            let was = std::mem::replace(&mut self.waiting, waiting);
            self.rewatch(&was, &self.waiting.clone(), RecursiveMode::NonRecursive);
        }
        self.watched != before
    }

    /// The applications directories that exist, and the ancestors to wait on for the rest.
    fn layout(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut watched = Vec::new();
        let mut waiting: Vec<PathBuf> = Vec::new();
        for dir in &self.dirs {
            if dir.is_dir() {
                watched.push(dir.clone());
            } else if let Some(ancestor) = dir.ancestors().skip(1).find(|path| path.is_dir())
                && !waiting.iter().any(|path| path == ancestor)
            {
                waiting.push(ancestor.to_path_buf());
            }
        }
        (watched, waiting)
    }

    fn rewatch(&mut self, was: &[PathBuf], now: &[PathBuf], mode: RecursiveMode) {
        for dir in was.iter().filter(|dir| !now.contains(dir)) {
            // The watch of a removed directory is gone with it.
            let _ = self.watcher.unwatch(dir);
        }
        for dir in now.iter().filter(|dir| !was.contains(dir)) {
            if let Err(err) = self.watcher.watch(Path::new(dir), mode) {
                tracing::warn!(?err, dir = %dir.display(), "desktop entries watch");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Long enough for a settled burst to come out, short enough for a test.
    const WAIT: Duration = Duration::from_secs(5);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("app-list-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn next(stream: &mut (impl Stream<Item = DesktopEntriesChanged> + Unpin)) -> bool {
        tokio::time::timeout(WAIT, stream.next()).await.is_ok()
    }

    async fn quiet(stream: &mut (impl Stream<Item = DesktopEntriesChanged> + Unpin)) -> bool {
        tokio::time::timeout(SETTLE * 3, stream.next())
            .await
            .is_err()
    }

    #[tokio::test]
    async fn an_entry_rewritten_in_place_is_a_change() {
        let root = scratch("rewrite");
        let dir = root.join("applications");
        std::fs::create_dir(&dir).unwrap();
        let entry = dir.join("vm.desktop");
        std::fs::write(&entry, "[Desktop Entry]\nName=old\n").unwrap();
        let mut stream = Box::pin(changes(vec![dir.clone()]));
        // The watch is set up once the stream is first polled.
        assert!(quiet(&mut stream).await);

        let part = dir.join("vm.desktop.part");
        std::fs::write(&part, "[Desktop Entry]\nName=new\n").unwrap();
        std::fs::rename(&part, &entry).unwrap();
        assert!(next(&mut stream).await);

        // Reading the entries back, as the applet does, is not a change.
        std::fs::read_to_string(&entry).unwrap();
        assert!(quiet(&mut stream).await);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn a_directory_made_after_the_start_is_watched() {
        let root = scratch("late");
        let dir = root.join("share").join("applications");
        let mut stream = Box::pin(changes(vec![dir.clone()]));
        assert!(quiet(&mut stream).await);

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("vm.desktop"), "[Desktop Entry]\nName=vm\n").unwrap();
        assert!(next(&mut stream).await);

        std::fs::write(dir.join("vm.desktop"), "[Desktop Entry]\nName=renamed\n").unwrap();
        assert!(next(&mut stream).await);

        // A neighbour of the directory is not watched.
        std::fs::write(root.join("share").join("recently-used.xbel"), "").unwrap();
        assert!(quiet(&mut stream).await);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
