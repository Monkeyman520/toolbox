use std::fs;
use std::process::{Command, Output};

use fsm_cli::meta::{ChunkMergeRecord, ChunkMergeStatus, MergeState, Meta};

fn fsm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fsm-cli")
}

fn run_fsm(args: &[&str]) -> Output {
    Command::new(fsm_bin())
        .args(args)
        .output()
        .expect("failed to execute fsm-cli binary")
}

fn make_pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push((state >> 56) as u8);
    }
    out
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_ok(out: &Output, context: &str) {
    assert!(
        out.status.success(),
        "{context} failed (code {:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        stdout_str(out),
        stderr_str(out)
    );
}

#[test]
fn e2e_dual_mode_split_and_strict_verified_merge() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("payload.bin");
    let data = make_pseudo_random(250_321, 42);
    fs::write(&src, &data).unwrap();

    // 1. Raw mode
    let raw_dir = dir.path().join("raw_chunks");
    let raw_out = dir.path().join("raw_restored.bin");
    let res = run_fsm(&[
        "split",
        src.to_str().unwrap(),
        "-o",
        raw_dir.to_str().unwrap(),
        "-s",
        "32K",
        "--format",
        "raw",
        "-w",
        "2",
    ]);
    assert_ok(&res, "raw split");

    let meta_path = raw_dir.join("payload.bin.meta.json");
    assert!(meta_path.is_file());

    let res = run_fsm(&[
        "merge",
        meta_path.to_str().unwrap(),
        "-o",
        raw_out.to_str().unwrap(),
        "--strict",
        "--verify-output",
    ]);
    assert_ok(&res, "raw strict verified merge");
    assert_eq!(fs::read(&raw_out).unwrap(), data);

    // 2. Embedded mode with whole-file hash
    let emb_dir = dir.path().join("emb_chunks");
    let emb_out = dir.path().join("emb_restored.bin");
    let res = run_fsm(&[
        "split",
        src.to_str().unwrap(),
        "-o",
        emb_dir.to_str().unwrap(),
        "-s",
        "32K",
        "--format",
        "embedded",
        "--with-file-hash",
        "-w",
        "2",
    ]);
    assert_ok(&res, "embedded split");
    assert!(!emb_dir.join("payload.bin.meta.json").exists());

    let res = run_fsm(&[
        "merge",
        emb_dir.to_str().unwrap(),
        "-o",
        emb_out.to_str().unwrap(),
        "--strict",
        "--verify-output",
    ]);
    assert_ok(&res, "embedded strict verified merge");
    assert_eq!(fs::read(&emb_out).unwrap(), data);
}

#[test]
fn e2e_embedded_rename_resilient_verify_and_merge() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("vm-disk.img");
    let data = make_pseudo_random(180_555, 99);
    fs::write(&src, &data).unwrap();

    let emb_dir = dir.path().join("chunks");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            emb_dir.to_str().unwrap(),
            "-s",
            "25K",
            "--format",
            "embedded",
            "--with-file-hash",
        ]),
        "embedded split",
    );

    // Arbitrarily rename every chunk and drop in an unrelated non-FSM1 file.
    let mut entries: Vec<_> = fs::read_dir(&emb_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for (idx, path) in entries.into_iter().rev().enumerate() {
        let renamed = emb_dir.join(format!("random_blob_{idx:03}.dat"));
        fs::rename(&path, &renamed).unwrap();
    }
    fs::write(emb_dir.join("readme.txt"), b"not an fsm chunk").unwrap();

    assert_ok(
        &run_fsm(&["verify", emb_dir.to_str().unwrap(), "-w", "2"]),
        "verify renamed embedded chunks",
    );

    let out = dir.path().join("restored.img");
    assert_ok(
        &run_fsm(&[
            "merge",
            emb_dir.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--strict",
            "--verify-output",
        ]),
        "merge renamed embedded chunks",
    );
    assert_eq!(fs::read(&out).unwrap(), data);
}

#[test]
fn e2e_embedded_hard_physical_size_cap() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("archive_5_5mb.bin");
    let data = make_pseudo_random(5_767_168, 777); // 5.5 MiB
    fs::write(&src, &data).unwrap();

    let emb_dir = dir.path().join("capped");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            emb_dir.to_str().unwrap(),
            "-s",
            "1M",
            "--format",
            "embedded",
            "--with-file-hash",
            "-w",
            "4",
        ]),
        "embedded 1M hard cap split",
    );

    let mut count = 0usize;
    for entry in fs::read_dir(&emb_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("fsm") {
            let len = fs::metadata(&path).unwrap().len();
            assert!(
                len <= 1_048_576,
                "chunk '{}' exceeded 1 MiB hard cap: {} bytes",
                path.display(),
                len
            );
            count += 1;
        }
    }
    assert!(count >= 6);

    let restored = dir.path().join("restored_5_5mb.bin");
    assert_ok(
        &run_fsm(&[
            "merge",
            emb_dir.to_str().unwrap(),
            "-o",
            restored.to_str().unwrap(),
            "--strict",
            "--verify-output",
        ]),
        "merge hard-capped chunks",
    );
    assert_eq!(fs::read(&restored).unwrap(), data);
}

#[test]
fn e2e_corrupt_chunk_10_sparse_merge_resplit_and_inplace_patch() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("db-backup.tar");
    let data = make_pseudo_random(130_000, 1234); // 13 chunks at 10K
    fs::write(&src, &data).unwrap();

    // --- Raw mode flow ---
    let raw_dir = dir.path().join("raw");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            raw_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
        ]),
        "raw split 13 chunks",
    );
    let meta_path = raw_dir.join("db-backup.tar.meta.json");
    let chunk10 = raw_dir.join("db-backup.tar.part0010");
    let mut tampered = fs::read(&chunk10).unwrap();
    tampered[0] ^= 0xFF;
    fs::write(&chunk10, &tampered).unwrap();

    let ver = run_fsm(&["verify", meta_path.to_str().unwrap()]);
    assert_eq!(ver.status.code(), Some(1));
    let ver_err = stderr_str(&ver);
    assert!(ver_err.contains("chunk #10"));
    assert!(ver_err.contains("--chunks 10"));

    let raw_out = dir.path().join("raw_sparse.tar");
    assert_ok(
        &run_fsm(&[
            "merge",
            meta_path.to_str().unwrap(),
            "-o",
            raw_out.to_str().unwrap(),
            "--sparse",
        ]),
        "raw sparse merge",
    );
    let sparse_bytes = fs::read(&raw_out).unwrap();
    assert_eq!(sparse_bytes.len(), data.len());
    let csize = 10 * 1024usize;
    assert!(sparse_bytes[9 * csize..10 * csize].iter().all(|&b| b == 0));

    // Re-split only chunk 10 inheriting chunk size from meta.json.
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            raw_dir.to_str().unwrap(),
            "--chunks",
            "10",
        ]),
        "raw --chunks 10 resplit",
    );
    assert_ok(
        &run_fsm(&[
            "merge",
            meta_path.to_str().unwrap(),
            "-o",
            raw_out.to_str().unwrap(),
            "--patch",
            "10",
            "--strict",
            "--verify-output",
        ]),
        "raw --patch 10 --strict --verify-output",
    );
    assert_eq!(fs::read(&raw_out).unwrap(), data);

    // --- Embedded mode flow (tamper header CRC32 on chunk 10) ---
    let emb_dir = dir.path().join("emb");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            emb_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "embedded",
            "--with-file-hash",
        ]),
        "embedded split 13+ chunks",
    );
    let emb_chunk10 = emb_dir.join("db-backup.tar.part0010.fsm");
    let mut emb_bytes = fs::read(&emb_chunk10).unwrap();
    // Corrupt MetaBody inside header (offset 11), keeping FSM1 magic intact.
    emb_bytes[11] ^= 0xAA;
    fs::write(&emb_chunk10, &emb_bytes).unwrap();

    let ver = run_fsm(&["verify", emb_dir.to_str().unwrap()]);
    assert_eq!(ver.status.code(), Some(1));
    let ver_err = stderr_str(&ver);
    assert!(ver_err.contains("HEADER_CORRUPT"));
    assert!(ver_err.contains("chunk #10"));
    assert!(ver_err.contains("--chunks 10"));

    let emb_out = dir.path().join("emb_sparse.tar");
    assert_ok(
        &run_fsm(&[
            "merge",
            emb_dir.to_str().unwrap(),
            "-o",
            emb_out.to_str().unwrap(),
            "--sparse",
        ]),
        "embedded sparse merge",
    );
    assert_eq!(fs::metadata(&emb_out).unwrap().len(), data.len() as u64);

    // Re-split only chunk 10 inheriting format, chunk_size, and with_file_hash!
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            emb_dir.to_str().unwrap(),
            "--chunks",
            "10",
        ]),
        "embedded --chunks 10 resplit",
    );
    assert_ok(
        &run_fsm(&[
            "merge",
            emb_dir.to_str().unwrap(),
            "-o",
            emb_out.to_str().unwrap(),
            "--patch",
            "10",
            "--strict",
            "--verify-output",
        ]),
        "embedded --patch 10 --strict --verify-output",
    );
    assert_eq!(fs::read(&emb_out).unwrap(), data);
}

#[test]
fn e2e_resumable_merge_midstream_failure_and_placeholder_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("dataset.bin");
    let data = make_pseudo_random(100_000, 555);
    fs::write(&src, &data).unwrap();

    let raw_dir = dir.path().join("raw");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            raw_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
        ]),
        "split 10 chunks",
    );
    let meta_path = raw_dir.join("dataset.bin.meta.json");

    // Corrupt chunk 5.
    let chunk5 = raw_dir.join("dataset.bin.part0005");
    fs::write(&chunk5, b"corrupted").unwrap();

    let out = dir.path().join("merged.bin");
    let tmp_path = dir.path().join("merged.bin.merging.tmp");
    let state_path = dir.path().join("merged.bin.merging.state.json");

    // First run with --resume --strict pauses at chunk 5 and retains checkpoint files.
    let fail = run_fsm(&[
        "merge",
        meta_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--resume",
        "--strict",
    ]);
    assert_eq!(fail.status.code(), Some(1));
    assert!(tmp_path.is_file());
    assert!(state_path.is_file());
    assert!(!out.exists());

    let state: MergeState =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state.completed.len(), 4);
    for idx in 1..=4 {
        assert_eq!(state.completed[&idx].status, ChunkMergeStatus::Ok);
    }
    assert!(!state.completed.contains_key(&5));

    // Also test PLACEHOLDER upgrade on resume: mark chunk 3 as PLACEHOLDER in state and zero chunk 3 in tmp.
    {
        let mut modified = state;
        modified.completed.insert(
            3,
            ChunkMergeRecord {
                status: ChunkMergeStatus::Placeholder,
                sha256: None,
            },
        );
        fs::write(
            &state_path,
            serde_json::to_string_pretty(&modified).unwrap(),
        )
        .unwrap();
    }

    // Repair chunk 5 and resume to completion.
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            raw_dir.to_str().unwrap(),
            "--chunks",
            "5",
        ]),
        "repair chunk 5",
    );

    assert_ok(
        &run_fsm(&[
            "merge",
            meta_path.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--resume",
            "--strict",
            "--verify-output",
        ]),
        "resume merge to completion",
    );
    assert_eq!(fs::read(&out).unwrap(), data);
    assert!(!state_path.exists());
    assert!(!tmp_path.exists());
}

#[test]
fn e2e_verify_output_fails_when_original_sha256_absent() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("nohash.bin");
    fs::write(&src, make_pseudo_random(40_000, 11)).unwrap();

    let emb_dir = dir.path().join("emb");
    assert_ok(
        &run_fsm(&[
            "split",
            src.to_str().unwrap(),
            "-o",
            emb_dir.to_str().unwrap(),
            "-s",
            "16K",
            "--format",
            "embedded",
        ]),
        "embedded split without file hash",
    );

    let out = dir.path().join("out.bin");
    let res = run_fsm(&[
        "merge",
        emb_dir.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--verify-output",
    ]);
    assert_eq!(res.status.code(), Some(1));
    assert!(stderr_str(&res).contains("original_sha256"));
}

#[test]
fn e2e_edge_cases_empty_mixed_duplicate_idempotent_and_patch_semantics() {
    let dir = tempfile::tempdir().unwrap();

    // 1. 0-byte empty file in raw & embedded modes.
    let empty_src = dir.path().join("empty.bin");
    fs::write(&empty_src, b"").unwrap();
    for fmt in ["raw", "embedded"] {
        let cdir = dir.path().join(format!("empty_{fmt}"));
        let out = dir.path().join(format!("empty_out_{fmt}.bin"));
        let mut split_args = vec![
            "split",
            empty_src.to_str().unwrap(),
            "-o",
            cdir.to_str().unwrap(),
            "-s",
            "4K",
            "--format",
            fmt,
        ];
        if fmt == "embedded" {
            split_args.push("--with-file-hash");
        }
        assert_ok(&run_fsm(&split_args), "empty split");

        let target = if fmt == "raw" {
            cdir.join("empty.bin.meta.json")
        } else {
            cdir.clone()
        };
        assert_ok(
            &run_fsm(&["verify", target.to_str().unwrap()]),
            "empty verify",
        );
        assert_ok(
            &run_fsm(&[
                "merge",
                target.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--strict",
                "--verify-output",
            ]),
            "empty merge",
        );
        assert_eq!(fs::read(&out).unwrap().len(), 0);
    }

    // 2. Mixed embedded directory requires --filter.
    let src_a = dir.path().join("alpha.bin");
    let src_b = dir.path().join("beta.bin");
    let data_a = make_pseudo_random(30_000, 1);
    let data_b = make_pseudo_random(25_000, 2);
    fs::write(&src_a, &data_a).unwrap();
    fs::write(&src_b, &data_b).unwrap();

    let mixed = dir.path().join("mixed");
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            mixed.to_str().unwrap(),
            "-s",
            "12K",
            "--format",
            "embedded",
            "--with-file-hash",
        ]),
        "split alpha",
    );
    assert_ok(
        &run_fsm(&[
            "split",
            src_b.to_str().unwrap(),
            "-o",
            mixed.to_str().unwrap(),
            "-s",
            "12K",
            "--format",
            "embedded",
            "--with-file-hash",
        ]),
        "split beta",
    );

    let amb = run_fsm(&["verify", mixed.to_str().unwrap()]);
    assert_eq!(amb.status.code(), Some(1));
    assert!(stderr_str(&amb).contains("--filter"));

    let out_a = dir.path().join("restored_alpha.bin");
    assert_ok(
        &run_fsm(&[
            "merge",
            mixed.to_str().unwrap(),
            "--filter",
            "alpha.bin",
            "-o",
            out_a.to_str().unwrap(),
            "--strict",
            "--verify-output",
        ]),
        "filtered merge alpha",
    );
    assert_eq!(fs::read(&out_a).unwrap(), data_a);

    // 3. Duplicate embedded indices: corrupt duplicate ignored when valid exists; conflicting valid fails.
    let dup_dir = dir.path().join("dup");
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            dup_dir.to_str().unwrap(),
            "-s",
            "12K",
            "--format",
            "embedded",
            "--with-file-hash",
        ]),
        "split dup",
    );
    let p1 = dup_dir.join("alpha.bin.part0001.fsm");
    let mut corrupt_copy = fs::read(&p1).unwrap();
    let last = corrupt_copy.len() - 1;
    corrupt_copy[last] ^= 0xFF;
    fs::write(dup_dir.join("alpha_corrupt_dup.fsm"), &corrupt_copy).unwrap();
    assert_ok(
        &run_fsm(&["verify", dup_dir.to_str().unwrap()]),
        "verify prefers valid duplicate",
    );

    // Create a second VALID chunk 1 with different content (from another file of same name/size/chunk_size).
    let alt_dir = dir.path().join("alt_src");
    fs::create_dir_all(&alt_dir).unwrap();
    let alt_a = alt_dir.join("alpha.bin");
    fs::write(&alt_a, make_pseudo_random(30_000, 999)).unwrap();
    let alt_chunks = dir.path().join("alt_chunks");
    assert_ok(
        &run_fsm(&[
            "split",
            alt_a.to_str().unwrap(),
            "-o",
            alt_chunks.to_str().unwrap(),
            "-s",
            "12K",
            "--format",
            "embedded",
        ]),
        "split alt alpha",
    );
    fs::copy(
        alt_chunks.join("alpha.bin.part0001.fsm"),
        dup_dir.join("conflict_valid_1.fsm"),
    )
    .unwrap();
    let conflict = run_fsm(&["verify", dup_dir.to_str().unwrap()]);
    assert_eq!(conflict.status.code(), Some(1));

    // 4. --patch --strict pre-validation & non-strict --patch physical zeroing & --patch/--resume conflict.
    let pdir = dir.path().join("patch_test");
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            pdir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
        ]),
        "split for patch semantics",
    );
    let pmeta = pdir.join("alpha.bin.meta.json");
    let target_file = dir.path().join("target_patch.bin");
    // Fill target file with 0xAB bytes of exact original_size.
    fs::write(&target_file, vec![0xABu8; data_a.len()]).unwrap();

    // Corrupt chunk 3 while chunk 2 is valid.
    fs::write(pdir.join("alpha.bin.part0003"), b"broken").unwrap();

    // --patch 2,3 --strict must fail BEFORE touching chunk 2 in target_file!
    let precheck_fail = run_fsm(&[
        "merge",
        pmeta.to_str().unwrap(),
        "-o",
        target_file.to_str().unwrap(),
        "--patch",
        "2,3",
        "--strict",
    ]);
    assert_eq!(precheck_fail.status.code(), Some(1));
    assert!(
        fs::read(&target_file).unwrap().iter().all(|&b| b == 0xAB),
        "--patch --strict modified output file despite pre-validation failure"
    );

    // Non-strict --patch 3 --sparse must STILL physically zero chunk 3 (replacing 0xAB with 0x00).
    assert_ok(
        &run_fsm(&[
            "merge",
            pmeta.to_str().unwrap(),
            "-o",
            target_file.to_str().unwrap(),
            "--patch",
            "3",
            "--sparse",
        ]),
        "non-strict patch zeroes bad chunk",
    );
    let patched = fs::read(&target_file).unwrap();
    let csize = 10 * 1024usize;
    assert!(patched[..2 * csize].iter().all(|&b| b == 0xAB));
    assert!(patched[2 * csize..].iter().all(|&b| b == 0x00));

    // --patch + --resume mutual exclusion.
    let conflict_cli = run_fsm(&["merge", pmeta.to_str().unwrap(), "--patch", "1", "--resume"]);
    assert!(!conflict_cli.status.success());

    // 5. Idempotent skip vs --force in raw mode.
    let idem_dir = dir.path().join("idem");
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            idem_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
        ]),
        "initial raw split",
    );
    let idem_meta: Meta =
        serde_json::from_str(&fs::read_to_string(idem_dir.join("alpha.bin.meta.json")).unwrap())
            .unwrap();
    assert_eq!(idem_meta.total_chunks, 3);
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            idem_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
        ]),
        "idempotent re-split",
    );
    assert_ok(
        &run_fsm(&[
            "split",
            src_a.to_str().unwrap(),
            "-o",
            idem_dir.to_str().unwrap(),
            "-s",
            "10K",
            "--format",
            "raw",
            "--force",
        ]),
        "forced re-split",
    );
    assert_ok(
        &run_fsm(&[
            "verify",
            idem_dir.join("alpha.bin.meta.json").to_str().unwrap(),
        ]),
        "verify after force split",
    );
}
