use rust_htslib::bam::{self, Header, Read};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Writes a small, valid unaligned BAM file with `n_records` reads to `path`.
fn write_sample_bam(path: &Path, n_records: usize) {
    let mut header = Header::new();
    let mut hd = bam::header::HeaderRecord::new(b"HD");
    hd.push_tag(b"VN", "1.6");
    header.push_record(&hd);

    let mut writer = bam::Writer::from_path(path, &header, bam::Format::Bam).unwrap();
    for i in 0..n_records {
        let mut record = bam::Record::new();
        record.set_tid(-1);
        record.set_pos(-1);
        record.set_flags(4); // unmapped
        let qname = format!("read{i}");
        record.set(qname.as_bytes(), None, b"ACGT", &[30, 30, 30, 30]);
        writer.write(&record).unwrap();
    }
}

/// Truncates a file partway through so that reading it hits an unrecoverable
/// BGZF error rather than a clean EOF.
fn corrupt_file(path: &Path) {
    let data = std::fs::read(path).unwrap();
    assert!(data.len() > 50, "fixture too small to truncate meaningfully");
    std::fs::write(path, &data[..data.len() / 2]).unwrap();
}

fn run_splitubam(dir: &Path, input: &Path, split: u32) -> (Option<i32>, String, String) {
    let bin = env!("CARGO_BIN_EXE_splitubam");
    let mut child = Command::new(bin)
        .current_dir(dir)
        .args([
            "--split",
            &split.to_string(),
            "--compression",
            "1",
            "--threads",
            "1",
            input.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Bound the wait so a regression to the old infinite-loop behavior fails
    // the test instead of hanging forever.
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            panic!("splitubam did not exit within the timeout (possible infinite loop)");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();

    (status.code(), stdout, stderr)
}

#[test]
fn splits_a_valid_bam_file() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "splitubam_test_happy_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("input.bam");
    write_sample_bam(&input, 10);

    let (code, stdout, stderr) = run_splitubam(&dir, &input, 2);

    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");

    let mut total_records = 0;
    for chunk in ["001.input.bam", "002.input.bam"] {
        let mut reader = bam::Reader::from_path(dir.join(chunk)).unwrap();
        total_records += reader.records().count();
    }
    assert_eq!(total_records, 10);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn reports_corrupted_input_once_instead_of_looping_forever() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "splitubam_test_corrupt_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("corrupt.bam");
    write_sample_bam(&input, 200);
    corrupt_file(&input);

    let (code, stdout, stderr) = run_splitubam(&dir, &input, 2);

    assert_ne!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");

    // The old behavior repeated this htslib log line indefinitely, producing
    // gigabytes of output. It should now be logged only a handful of times.
    let repeats = stderr
        .lines()
        .filter(|line| line.contains("bgzf_read"))
        .count();
    assert!(
        repeats < 10,
        "expected the bgzf_read error to be logged only a few times, got {repeats}:\n{stderr}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn pg_header_records_the_crate_version() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "splitubam_test_pg_version_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("input.bam");
    write_sample_bam(&input, 10);

    let (code, stdout, stderr) = run_splitubam(&dir, &input, 2);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");

    let expected_vn = format!("VN:{}", env!("CARGO_PKG_VERSION"));
    for chunk in ["001.input.bam", "002.input.bam"] {
        let reader = bam::Reader::from_path(dir.join(chunk)).unwrap();
        let header = String::from_utf8(reader.header().as_bytes().to_vec()).unwrap();
        let pg_line = header
            .lines()
            .find(|line| line.starts_with("@PG") && line.contains("ID:splitbam"))
            .unwrap_or_else(|| panic!("no splitbam @PG line in {chunk}:\n{header}"));
        assert!(
            pg_line.split('\t').any(|field| field == expected_vn),
            "expected {expected_vn} in {chunk} @PG line: {pg_line}"
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}
