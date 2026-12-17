//! The artifact files, without a daemon: writing a result into an Arrow IPC
//! file within its row and byte caps, reading it back by pages, removing
//! abandoned and unrecorded files, and keeping field metadata, dictionary
//! and nested columns intact.
//!
//! Pages are decoded with the `arrow-ipc` stream reader and compared with
//! the batches that were written.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::num::NonZeroUsize;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow_ipc::reader::{FileReader, StreamReader};
use noetaxis_core::arrow::array::{
    Array, ArrayRef, Int64Array, RecordBatch, StringArray, StructArray,
};
use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::{
    Connection, Connector, DataType, Field, QueryOptions, Schema, SchemaRef, SourceConfig,
    SourceKind,
};
use noetaxis_daemon::artifact::{
    ARTIFACTS_DIR, ArtifactDir, ArtifactError, Caps, FinishedArtifact, MAX_PAGE_ROWS,
    TEMP_EXTENSION,
};

use scratch_support::Scratch;

/// The rows of a batch the engines hand over by default.
const BATCH_ROWS: usize = 8192;

/// A fresh state directory for one test, under the target tmp dir, that no
/// other test or run uses; it exists and is empty.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-artifact-files", test);
    fs::create_dir(&dir).unwrap();
    dir
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The names in the artifact directory, in order.
fn listing(dir: &ArtifactDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A schema of an integer and a nullable text column.
fn schema() -> SchemaRef {
    Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("label", DataType::Utf8, true),
    ]))
}

/// A batch of `rows` rows numbered from `first`, every seventh label null.
fn batch(schema: &SchemaRef, first: i64, rows: usize) -> RecordBatch {
    let ids: Vec<i64> = (first..first + rows as i64).collect();
    let labels: Vec<Option<String>> = ids
        .iter()
        .map(|id| (id % 7 != 0).then(|| format!("row number {id}")))
        .collect();
    RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(ids)) as ArrayRef,
            Arc::new(StringArray::from(labels)) as ArrayRef,
        ],
    )
    .unwrap()
}

/// Consecutive batches of the given sizes.
fn batches(schema: &SchemaRef, sizes: &[usize]) -> Vec<RecordBatch> {
    let mut first = 0;
    sizes
        .iter()
        .map(|&rows| {
            let batch = batch(schema, first, rows);
            first += rows as i64;
            batch
        })
        .collect()
}

/// The rows `offset..offset + len` of `batches`, as slices of them.
fn rows_of(batches: &[RecordBatch], offset: usize, len: usize) -> Vec<RecordBatch> {
    let mut slices = Vec::new();
    let (mut start, end) = (0, offset + len);
    for batch in batches {
        let batch_end = start + batch.num_rows();
        if batch_end > offset && start < end {
            let from = offset.saturating_sub(start);
            let to = batch.num_rows().min(end - start);
            slices.push(batch.slice(from, to - from));
        }
        start = batch_end;
    }
    slices
}

/// Asserts that `left` and `right` hold the same schema and the same rows in
/// the same order, however they are cut into batches.
#[track_caller]
fn assert_same_rows(left: &[RecordBatch], right: &[RecordBatch]) {
    assert_eq!(rows(left), rows(right), "row counts");
    let mut offset = 0;
    for batch in left {
        let other = rows_of(right, offset, batch.num_rows());
        let mut inner = 0;
        for piece in other {
            assert_eq!(
                batch.slice(inner, piece.num_rows()),
                piece,
                "rows from {}",
                offset + inner
            );
            inner += piece.num_rows();
        }
        offset += batch.num_rows();
    }
}

/// Writes `batches` as the artifact of `query_id` within `caps`, and
/// answers what the writer said after each batch with the finished file.
fn write(
    dir: &ArtifactDir,
    query_id: &str,
    schema: &SchemaRef,
    batches: &[RecordBatch],
    caps: Caps,
) -> (Vec<bool>, FinishedArtifact) {
    let mut writer = dir.create(query_id, schema, caps).unwrap();
    let mut more = Vec::new();
    for batch in batches {
        more.push(writer.write(batch).unwrap());
    }
    (more, writer.finish().unwrap())
}

/// Every batch of the finished artifact file at `path`, read whole.
fn read_file(path: &Path) -> (SchemaRef, Vec<RecordBatch>) {
    let reader = FileReader::try_new(BufReader::new(File::open(path).unwrap()), None).unwrap();
    let schema = reader.schema();
    (schema, reader.map(Result::unwrap).collect())
}

/// The schema and the batches of one page, an IPC stream whose first
/// message must be the schema.
fn decode(page: &[u8]) -> (SchemaRef, Vec<RecordBatch>) {
    let reader = StreamReader::try_new(Cursor::new(page), None).unwrap();
    let schema = reader.schema();
    let batches: Vec<RecordBatch> = reader.map(Result::unwrap).collect();
    (schema, batches)
}

fn page(
    dir: &ArtifactDir,
    artifact: &FinishedArtifact,
    offset: u64,
    limit: u64,
) -> (SchemaRef, Vec<RecordBatch>) {
    decode(
        &dir.read_page(&artifact.relative_path, &artifact.batch_rows, offset, limit)
            .unwrap(),
    )
}

fn rows(batches: &[RecordBatch]) -> usize {
    batches.iter().map(RecordBatch::num_rows).sum()
}

fn caps(max_rows: u64, max_bytes: u64) -> Caps {
    Caps {
        max_rows,
        max_bytes,
    }
}

#[test]
fn a_multi_batch_table_round_trips_with_its_batch_rows() {
    let state = scratch("round-trip");
    let dir = ArtifactDir::open(&state).unwrap();
    assert_eq!(dir.path(), state.join(ARTIFACTS_DIR));
    assert_eq!(mode(dir.path()), 0o700);

    let schema = schema();
    let written = batches(&schema, &[1000, 1, 0, 2500, 700]);
    let (more, artifact) = write(&dir, "qry_round", &schema, &written, Caps::default());

    assert_eq!(more, [true; 5]);
    assert_eq!(artifact.relative_path, "artifacts/qry_round.arrow");
    assert_eq!(artifact.row_count, 4201);
    assert_eq!(artifact.batch_rows, [1000, 1, 2500, 700], "no empty batch");
    assert!(!artifact.truncated);
    assert_eq!(artifact.schema, schema);
    let path = dir.resolve(&artifact.relative_path).unwrap();
    assert_eq!(path, dir.final_path("qry_round").unwrap());
    assert_eq!(fs::metadata(&path).unwrap().len(), artifact.byte_size);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(listing(&dir), ["qry_round.arrow"], "no temporary file");

    let (read_schema, read) = read_file(&path);
    assert_eq!(read_schema, schema);
    assert_eq!(read.len(), 4);
    assert_same_rows(&read, &written);
}

#[test]
fn pages_smaller_than_a_batch_and_across_batch_boundaries_equal_the_whole() {
    let state = scratch("pages");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    // Several times the default batch size, with a short batch inside.
    let written = batches(
        &schema,
        &[BATCH_ROWS, BATCH_ROWS, 5, BATCH_ROWS, BATCH_ROWS, 1234],
    );
    let (_, artifact) = write(&dir, "qry_pages", &schema, &written, Caps::default());
    assert_eq!(artifact.row_count, rows(&written) as u64);

    for size in [1000, 3000, BATCH_ROWS as u64, 10_000, 25_000] {
        let mut pages = Vec::new();
        let mut offset = 0;
        while offset < artifact.row_count {
            let (page_schema, batches) = page(&dir, &artifact, offset, size);
            assert_eq!(page_schema, schema, "the schema comes first in every page");
            let page_rows = rows(&batches) as u64;
            assert_eq!(page_rows, size.min(artifact.row_count - offset));
            pages.extend(batches);
            offset += size;
        }
        assert_same_rows(&pages, &written);
    }

    // One page starting inside a batch and ending inside a later one.
    let (_, batches) = page(&dir, &artifact, 8000, 8400);
    assert_same_rows(&batches, &rows_of(&written, 8000, 8400));
}

#[test]
fn a_page_is_at_most_the_maximum_page_size() {
    let state = scratch("page-maximum");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema: SchemaRef = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]));
    let sizes = [BATCH_ROWS; 13];
    let written: Vec<RecordBatch> = {
        let mut first = 0;
        sizes
            .iter()
            .map(|&rows| {
                let ids: Vec<i64> = (first..first + rows as i64).collect();
                first += rows as i64;
                RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(ids))]).unwrap()
            })
            .collect()
    };
    let (_, artifact) = write(&dir, "qry_max", &schema, &written, Caps::default());
    assert!(artifact.row_count > MAX_PAGE_ROWS);

    let (_, batches) = page(&dir, &artifact, 0, u64::MAX);
    assert_eq!(rows(&batches) as u64, MAX_PAGE_ROWS);
    assert_same_rows(&batches, &rows_of(&written, 0, MAX_PAGE_ROWS as usize));
}

#[test]
fn a_page_past_the_end_is_a_schema_only_stream() {
    let state = scratch("past-the-end");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[100, 50]);
    let (_, artifact) = write(&dir, "qry_end", &schema, &written, Caps::default());

    for (offset, limit) in [(150, 10), (1000, 10), (0, 0), (u64::MAX, u64::MAX)] {
        let (page_schema, batches) = page(&dir, &artifact, offset, limit);
        assert_eq!(page_schema, schema, "offset {offset}, limit {limit}");
        assert!(batches.is_empty(), "offset {offset}, limit {limit}");
    }

    let (_, empty) = write(&dir, "qry_empty", &schema, &[], Caps::default());
    assert_eq!(empty.row_count, 0);
    assert!(empty.batch_rows.is_empty());
    assert!(!empty.truncated);
    let (page_schema, batches) = page(&dir, &empty, 0, 10);
    assert_eq!(page_schema, schema);
    assert!(batches.is_empty());
}

#[test]
fn a_page_of_a_file_that_does_not_match_its_record_is_refused() {
    let state = scratch("mismatch");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let (_, artifact) = write(
        &dir,
        "qry_mismatch",
        &schema,
        &batches(&schema, &[10, 10]),
        Caps::default(),
    );
    for wrong in [vec![10], vec![10, 10, 10], vec![10, 9]] {
        let error = dir
            .read_page(&artifact.relative_path, &wrong, 0, 100)
            .unwrap_err();
        assert!(
            matches!(error, ArtifactError::Mismatch { .. }),
            "{wrong:?}: {error}"
        );
    }
}

#[test]
fn a_low_row_cap_truncates_within_the_cap() {
    let state = scratch("row-cap");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[1000, 1000, 1000, 1000]);

    let (more, artifact) = write(&dir, "qry_rows", &schema, &written, caps(2500, u64::MAX));
    assert_eq!(more, [true, true, false, false]);
    assert!(artifact.truncated);
    assert_eq!(artifact.row_count, 2500);
    assert_eq!(artifact.batch_rows, [1000, 1000, 500]);
    let (_, read) = read_file(&dir.resolve(&artifact.relative_path).unwrap());
    assert_same_rows(&read, &rows_of(&written, 0, 2500));

    // Rows that end exactly at the cap are the whole result.
    let (_, exact) = write(
        &dir,
        "qry_exact",
        &schema,
        &written[..2],
        caps(2000, u64::MAX),
    );
    assert!(!exact.truncated);
    assert_eq!(exact.row_count, 2000);

    // One more row after the cap is a row left out.
    let (more, over) = write(
        &dir,
        "qry_over",
        &schema,
        &written[..3],
        caps(2000, u64::MAX),
    );
    assert_eq!(more, [true, true, false]);
    assert!(over.truncated);
    assert_eq!(over.row_count, 2000);

    // A cap of zero rows keeps the schema only.
    let (_, none) = write(&dir, "qry_none", &schema, &written, caps(0, u64::MAX));
    assert!(none.truncated);
    assert_eq!(none.row_count, 0);
}

#[test]
fn a_low_byte_cap_truncates_within_the_cap() {
    let state = scratch("byte-cap");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[1000; 10]);
    let total = rows(&written) as u64;
    let (_, full) = write(&dir, "qry_full", &schema, &written, Caps::default());
    assert!(!full.truncated);

    let mut previous_rows = 0;
    for (index, cap) in [2_000, 4_096, 20_000, 50_000, 123_457, full.byte_size - 1]
        .into_iter()
        .enumerate()
    {
        let query_id = format!("qry_bytes{index}");
        let (more, artifact) = write(&dir, &query_id, &schema, &written, caps(u64::MAX, cap));
        assert!(artifact.truncated, "cap {cap}");
        assert!(more.contains(&false), "cap {cap}");
        assert!(
            artifact.byte_size <= cap,
            "cap {cap}: {}",
            artifact.byte_size
        );
        assert!(artifact.row_count < total, "cap {cap}");
        assert!(artifact.row_count >= previous_rows, "cap {cap}");
        if cap >= 4_096 {
            assert!(artifact.row_count > 0, "cap {cap} keeps some rows");
        }
        previous_rows = artifact.row_count;
        let path = dir.resolve(&artifact.relative_path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), artifact.byte_size);
        let (_, read) = read_file(&path);
        // The rows kept are the first rows.
        assert_same_rows(&read, &rows_of(&written, 0, artifact.row_count as usize));
    }

    // Exactly the size of the whole result is enough when the bound is.
    let (_, roomy) = write(
        &dir,
        "qry_roomy",
        &schema,
        &written,
        caps(u64::MAX, full.byte_size + 4096),
    );
    assert!(!roomy.truncated);
    assert_eq!(roomy.row_count, total);
}

#[test]
fn a_byte_cap_below_an_empty_result_is_refused_and_leaves_no_file() {
    let state = scratch("byte-cap-too-small");
    let dir = ArtifactDir::open(&state).unwrap();
    let error = dir
        .create("qry_tiny", &schema(), caps(u64::MAX, 100))
        .unwrap_err();
    assert!(
        matches!(error, ArtifactError::ByteCapTooSmall { cap: 100, .. }),
        "{error}"
    );
    assert!(listing(&dir).is_empty());
}

#[test]
fn a_result_under_both_caps_is_not_truncated() {
    let state = scratch("under-caps");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[1000, 1000]);
    let (more, artifact) = write(&dir, "qry_under", &schema, &written, caps(2001, 1 << 20));
    assert_eq!(more, [true, true]);
    assert!(!artifact.truncated);
    assert_eq!(artifact.row_count, 2000);
    assert!(artifact.byte_size <= 1 << 20);
}

#[test]
fn an_aborted_or_dropped_writer_leaves_no_file() {
    let state = scratch("abort");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[100, 100]);

    let mut writer = dir.create("qry_aborted", &schema, Caps::default()).unwrap();
    writer.write(&written[0]).unwrap();
    let temp = dir.temp_path("qry_aborted").unwrap();
    assert!(temp.is_file());
    assert!(temp.to_str().unwrap().ends_with(TEMP_EXTENSION));
    assert_eq!(mode(&temp), 0o600);
    writer.abort().unwrap();
    assert!(listing(&dir).is_empty());

    let mut writer = dir.create("qry_dropped", &schema, Caps::default()).unwrap();
    writer.write(&written[0]).unwrap();
    writer.write(&written[1]).unwrap();
    drop(writer);
    assert!(listing(&dir).is_empty());

    drop(dir.create("qry_unused", &schema, Caps::default()).unwrap());
    assert!(listing(&dir).is_empty());
}

#[test]
fn sweep_removes_temporary_and_unrecorded_files_and_keeps_recorded_ones() {
    let state = scratch("sweep");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let written = batches(&schema, &[100, 100]);
    let (_, kept) = write(&dir, "qry_kept", &schema, &written, Caps::default());
    let (_, unrecorded) = write(&dir, "qry_unrecorded", &schema, &written, Caps::default());
    fs::write(dir.temp_path("qry_partial").unwrap(), b"half a file").unwrap();
    fs::write(dir.path().join("stray"), b"not an artifact").unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("nested/inside"), b"x").unwrap();
    fs::write(dir.final_path("qry_corrupt").unwrap(), b"not arrow").unwrap();
    let before = fs::read(dir.resolve(&kept.relative_path).unwrap()).unwrap();

    let report = dir
        .sweep([
            kept.relative_path.as_str(),
            "artifacts/qry_missing.arrow",
            "artifacts/qry_corrupt.arrow",
            "graphs/qry_elsewhere.arrow",
        ])
        .unwrap();

    assert_eq!(
        report.removed,
        [
            "nested",
            "qry_partial.arrow.tmp",
            "qry_unrecorded.arrow",
            "stray"
        ]
    );
    assert_eq!(
        report.missing,
        ["artifacts/qry_missing.arrow", "graphs/qry_elsewhere.arrow"]
    );
    assert_eq!(report.unreadable, ["artifacts/qry_corrupt.arrow"]);
    assert_eq!(listing(&dir), ["qry_corrupt.arrow", "qry_kept.arrow"]);
    assert!(!state.join(&unrecorded.relative_path).exists());
    let kept_path = dir.resolve(&kept.relative_path).unwrap();
    assert_eq!(fs::read(&kept_path).unwrap(), before);
    let (_, read) = read_file(&kept_path);
    assert_same_rows(&read, &written);

    // A second sweep finds nothing more to remove.
    let again = dir.sweep([kept.relative_path.as_str()]).unwrap();
    assert_eq!(again.removed, ["qry_corrupt.arrow"]);
    assert_eq!(listing(&dir), ["qry_kept.arrow"]);
}

#[test]
fn remove_deletes_a_recorded_file_and_paths_outside_the_directory_are_refused() {
    let state = scratch("remove");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = schema();
    let (_, artifact) = write(
        &dir,
        "qry_removed",
        &schema,
        &batches(&schema, &[10]),
        Caps::default(),
    );
    dir.remove(&artifact.relative_path).unwrap();
    assert!(listing(&dir).is_empty());
    dir.remove(&artifact.relative_path).unwrap();

    for relative_path in [
        "artifacts/../store.sqlite3",
        "artifacts/qry_x.arrow.tmp",
        "artifacts/sub/qry_x.arrow",
        "graphs/qry_x.arrow",
        "/artifacts/qry_x.arrow",
        "artifacts/.arrow",
        "qry_x.arrow",
    ] {
        assert!(
            matches!(
                dir.resolve(relative_path),
                Err(ArtifactError::InvalidName(_))
            ),
            "{relative_path}"
        );
    }
    for query_id in ["", "..", "a/b", "qry x"] {
        assert!(
            matches!(
                ArtifactDir::relative_path(query_id),
                Err(ArtifactError::InvalidName(_))
            ),
            "{query_id:?}"
        );
    }
}

#[test]
fn field_and_schema_metadata_survive_the_round_trip() {
    let state = scratch("metadata");
    let dir = ArtifactDir::open(&state).unwrap();
    let schema = Arc::new(Schema::new_with_metadata(
        vec![
            Field::new("amount", DataType::Utf8, true).with_metadata(HashMap::from([(
                "noetaxis.postgres.type".to_owned(),
                "numeric(10,2)".to_owned(),
            )])),
            Field::new("id", DataType::Int64, false),
        ],
        HashMap::from([("origin".to_owned(), "a test".to_owned())]),
    ));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec![Some("42.00"), None, Some("18.50")])) as ArrayRef,
            Arc::new(Int64Array::from(vec![1, 2, 3])) as ArrayRef,
        ],
    )
    .unwrap();
    let (_, artifact) = write(
        &dir,
        "qry_metadata",
        &schema,
        std::slice::from_ref(&batch),
        Caps::default(),
    );

    let (file_schema, read) = read_file(&dir.resolve(&artifact.relative_path).unwrap());
    assert_eq!(file_schema, schema);
    assert_same_rows(&read, std::slice::from_ref(&batch));
    let (page_schema, paged) = page(&dir, &artifact, 1, 2);
    assert_eq!(page_schema, schema);
    assert_eq!(
        page_schema.field(0).metadata()["noetaxis.postgres.type"],
        "numeric(10,2)"
    );
    assert_same_rows(&paged, &[batch.slice(1, 2)]);
}

/// The `users.csv` fixture as a DuckDB file source.
fn users() -> SourceConfig {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/data/users.csv");
    SourceConfig::new("users", SourceKind::File, path.to_str().unwrap()).unwrap()
}

#[test]
fn dictionary_and_nested_columns_from_duckdb_over_fixture_data_survive_the_round_trip() {
    let state = scratch("duckdb");
    let dir = ArtifactDir::open(&state).unwrap();
    let connector = DuckDbConnector::from_config(users()).unwrap();
    let mut connection = connector.connect().unwrap();
    let options = QueryOptions::with_max_batch_rows(NonZeroUsize::new(2).unwrap());
    let sql = "SELECT id, \
               CAST(plan AS ENUM('free', 'paid', 'team')) AS plan, \
               {'name': name, 'initial': name[1]} AS person, \
               [id, id * 10] AS pair \
               FROM users ORDER BY id";
    let stream = connection.execute(sql, &options).unwrap();
    let schema = stream.schema();
    let written: Vec<RecordBatch> = stream.map(Result::unwrap).collect();
    assert!(written.len() > 1, "several batches: {}", written.len());
    assert!(
        matches!(schema.field(1).data_type(), DataType::Dictionary(_, _)),
        "{:?}",
        schema.field(1)
    );
    assert!(matches!(schema.field(2).data_type(), DataType::Struct(_)));
    assert!(matches!(schema.field(3).data_type(), DataType::List(_)));

    let (_, artifact) = write(&dir, "qry_duckdb", &schema, &written, Caps::default());
    assert_eq!(artifact.row_count, 5);

    let (file_schema, read) = read_file(&dir.resolve(&artifact.relative_path).unwrap());
    assert_eq!(file_schema, schema);
    assert_same_rows(&read, &written);

    let mut pages = Vec::new();
    for offset in 0..5 {
        let (page_schema, batches) = page(&dir, &artifact, offset, 1);
        assert_eq!(page_schema, schema);
        pages.extend(batches);
    }
    assert_same_rows(&pages, &written);
    let person = pages[4]
        .column(2)
        .as_any()
        .downcast_ref::<StructArray>()
        .unwrap();
    assert_eq!(person.len(), 1);
}
