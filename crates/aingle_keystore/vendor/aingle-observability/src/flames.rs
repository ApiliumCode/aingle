use std::path::PathBuf;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub(crate) struct FlameTimed {
    path: PathBuf,
}

impl FlameTimed {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for FlameTimed {
    fn drop(&mut self) {
        save_flamegraph(self.path.clone());
    }
}

pub(crate) fn toml_path() -> Option<PathBuf> {
    let path = std::env::var_os("CARGO_MANIFEST_DIR").or_else(|| {
        println!("failed to get cargo manifest dir for flames");
        None
    })?;
    Some(PathBuf::from(path))
}

fn timestamp(now: OffsetDateTime) -> Option<String> {
    let now = now.replace_nanosecond(0).ok()?.format(&Rfc3339).ok()?;
    #[cfg(windows)]
    let now = now.replace(':', "-");
    Some(now)
}

fn save_flamegraph(path: PathBuf) -> Option<()> {
    println!("path {:?}", path);
    let now = timestamp(OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc()))?;
    let inf = std::fs::File::open(path.join("flames.folded"))
        .ok()
        .or_else(|| {
            eprintln!("failed to create flames dir");
            None
        })?;
    let reader = std::io::BufReader::new(inf);

    let out = std::fs::File::create(path.join(format!("tracing_flame_{}.svg", now)))
        .ok()
        .or_else(|| {
            eprintln!("failed to create flames inferno");
            None
        })?;
    let writer = std::io::BufWriter::new(out);

    let mut opts = inferno::flamegraph::Options::default();
    inferno::flamegraph::from_reader(&mut opts, reader, writer).unwrap();
    Some(())
}

#[test]
fn flamegraph_timestamp_has_whole_seconds_and_an_offset() {
    let time = OffsetDateTime::UNIX_EPOCH
        .replace_nanosecond(123_456_789)
        .unwrap();
    let local = time.to_offset(time::UtcOffset::from_hms(-5, 0, 0).unwrap());
    if cfg!(windows) {
        assert_eq!(timestamp(time).unwrap(), "1970-01-01T00-00-00Z");
        assert_eq!(timestamp(local).unwrap(), "1969-12-31T19-00-00-05-00");
    } else {
        assert_eq!(timestamp(time).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(local).unwrap(), "1969-12-31T19:00:00-05:00");
    }
}
