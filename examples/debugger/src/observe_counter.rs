//! Observe a headless counter and optionally save its dispatches to a file.

use std::{env, io, path::Path};

use serde::Serialize;
use serde_json::json;
use tui_dispatch::{
    observe::{DebugCollector, DebugRecord, DebugStoreExt},
    recording::RecordingWriter,
    ReducerResult, Store,
};

#[derive(tui_dispatch::Action, Clone, Debug, Serialize)]
enum Action {
    Add(u32),
}

fn collect() -> Vec<DebugRecord> {
    let collector = DebugCollector::new(json!(0), 8);
    let mut store = Store::new(0, |count, Action::Add(amount)| -> ReducerResult {
        *count += amount;
        ReducerResult::changed()
    })
    .with_observer(collector.observer());

    store.dispatch(Action::Add(2));
    store.dispatch(Action::Add(3));
    collector.records()
}

fn record(path: &Path, records: &[DebugRecord]) -> io::Result<()> {
    let mut writer = RecordingWriter::create(path)?;
    for entry in records {
        writer.append(entry)?;
    }
    writer.finish()
}

fn main() -> io::Result<()> {
    let records = collect();
    if let Some(path) = env::args_os().nth(1) {
        record(Path::new(&path), &records)?;
    }
    for entry in records {
        println!("{} {} count={}", entry.sequence, entry.name, entry.state);
    }
    Ok(())
}

#[cfg(test)]
mod support;

#[cfg(test)]
#[test]
fn recording_preserves_observed_dispatches() {
    use tui_dispatch::{recording::RecordingReader, records::SnapshotRecord};

    let records = collect();
    let directory = support::TempDir::new();
    let path = directory.path().join("counter.tuidbg");
    record(&path, &records).unwrap();
    let saved = RecordingReader::open(&path).unwrap().read_all().unwrap();

    assert_eq!(
        saved,
        records
            .into_iter()
            .map(SnapshotRecord::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        saved.iter().map(|entry| &entry.state).collect::<Vec<_>>(),
        [&json!(2), &json!(5)]
    );
}
