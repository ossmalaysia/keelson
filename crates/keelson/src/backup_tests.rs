use crate::backup::*;
use std::{fs, io::Cursor};

#[test]
fn backup_recovery_key_round_trip() {
    for key in [[0; 32], [255; 32], random().unwrap()] {
        assert_eq!(parse_key(&key_text(&key)).unwrap(), key);
    }
    for s in ["", "KBK1-secret", &key_text(&[255; 32]).replace('Q', "R")] { assert!(parse_key(s).is_err()); }
}
#[test]
fn backup_chunks_round_trip_wrong_key_tamper_truncation() {
    let key = [42; 32];
    for size in [0, 1, 1048576, 2097159] {
        let plain = vec![17; size];
        let mut sealed = Vec::new();
        encrypt(Cursor::new(&plain), &mut sealed, &key).unwrap();
        let mut opened = Vec::new();
        decrypt(Cursor::new(&sealed), &mut opened, &key).unwrap();
        assert_eq!(opened, plain);
        assert!(decrypt(Cursor::new(&sealed), Vec::new(), &[43; 32]).is_err());
        for end in [0, 5, 44, 45, sealed.len() - 1] { assert!(decrypt(Cursor::new(&sealed[..end]), Vec::new(), &key).is_err()); }
        for pos in [5, 13, 45, 49, 50, sealed.len() - 1] {
            let mut bad = sealed.clone(); bad[pos] ^= 1;
            assert!(decrypt(Cursor::new(bad), Vec::new(), &key).is_err());
        }
        sealed.push(0);
        assert!(decrypt(Cursor::new(sealed), Vec::new(), &key).is_err());
    }
}
#[test]
fn backup_archives_use_distinct_keys() {
    let mut a = Vec::new(); let mut b = Vec::new();
    encrypt(Cursor::new(b"hello"), &mut a, &[0; 32]).unwrap();
    encrypt(Cursor::new(b"hello"), &mut b, &[0; 32]).unwrap();
    assert_ne!(a[13..], b[13..]);
}
#[test]
fn backup_archive_restore_round_trip_refuses_nonempty() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let src = tmp.0.join("src"); fs::create_dir_all(src.join("files/nested")).unwrap();
    fs::write(src.join("keelson.db"), b"database").unwrap();
    fs::write(src.join("contract.yaml"), b"app: test").unwrap();
    fs::write(src.join("files/nested/photo"), b"photo").unwrap();
    let mut gz = Vec::new(); archive(&src, &mut gz, "test", "2026-12-03T00:00:00Z", 3).unwrap();
    let file = tmp.0.join("test.kbak");
    encrypt(Cursor::new(gz), private_file(&file).unwrap(), &[1; 32]).unwrap();
    let out = tmp.0.join("out"); restore(&file, &[1; 32], &out).unwrap();
    assert_eq!(fs::read(out.join("files/nested/photo")).unwrap(), b"photo");
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(out.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["record_count"], 3); assert_eq!(manifest["file_count"], 1);
    assert!(restore(&file, &[1; 32], &out).is_err());
    let wrong = tmp.0.join("wrong"); assert!(restore(&file, &[2; 32], &wrong).is_err()); assert!(!wrong.exists());
    let empty = tmp.0.join("empty"); fs::create_dir(&empty).unwrap(); restore(&file, &[1; 32], &empty).unwrap();
}
#[test]
fn backup_folder_retention_keeps_n_and_other_apps() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let p = Folder(tmp.0.join("provider")); p.check().unwrap();
    let source = tmp.0.join("source"); fs::write(&source, b"archive").unwrap();
    for n in ["keelson-test-20261201-000000.kbak", "keelson-test-20261202-000000.kbak", "keelson-test-20261203-000000.kbak", "keelson-other-20261201-000000.kbak", "keelson-test-not-a-date.kbak"] { p.put(n, &source).unwrap(); }
    assert!(p.put("keelson-test-20261203-000000.kbak", &source).is_err());
    assert!(p.put("../escape", &source).is_err());
    retain(&p, "test", 2).unwrap();
    let names = p.list().unwrap(); assert_eq!(names.len(), 4);
    assert!(!names.iter().any(|(n, _)| n == "keelson-test-20261201-000000.kbak"));
    assert!(retain(&p, "test", 0).is_err());
}
#[cfg(unix)]
#[test]
fn backup_refuses_symlinks_and_private_scratch() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    assert_eq!(fs::metadata(&tmp.0).unwrap().permissions().mode() & 0o777, 0o700);
    let file = tmp.0.join("private"); private_file(&file).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    symlink(&file, tmp.0.join("link")).unwrap();
    assert!(members(&tmp.0, &tmp.0).is_err());
    let p = Folder(tmp.0.clone()); assert!(p.get("link", &tmp.0.join("copy")).is_err());
    assert!(restore(&file, &[0; 32], &tmp.0.join("link")).is_err());
}

#[test]
fn backup_cli_snapshot_list_restore_and_failed_upload_keeps_history() {
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let db_path = tmp.0.join("live.db");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch("CREATE TABLE Item(id TEXT, data TEXT); INSERT INTO Item VALUES ('1', '{}');").unwrap();
    let contract = tmp.0.join("contract.yaml");
    fs::write(&contract, b"app: {name: test}\nentities: {Item: {fields: {}}}\n").unwrap();
    fs::create_dir(tmp.0.join("files")).unwrap();
    fs::write(tmp.0.join("files/upload"), b"uploaded").unwrap();
    let provider = tmp.0.join("provider");
    let key = key_text(&[9; 32]);
    let args = vec!["--to".into(), format!("folder:{}", provider.display()), "--db".into(), db_path.to_str().unwrap().into(),
        "--contract".into(), contract.to_str().unwrap().into(), "--key".into(), key.clone(), "--keep".into(), "1".into()];
    crate::backup_cli::run(&args, false).unwrap();
    crate::backup_cli::run(&["list".into(), args[0].clone(), args[1].clone()], false).unwrap();
    let p = Folder(provider);
    let name = p.list().unwrap()[0].0.clone();
    let old = "keelson-test-20000101-000000.kbak";
    p.put(old, &db_path).unwrap();
    // An invalid source fails before publication or retention.
    let mut bad = args.clone(); bad[3] = tmp.0.join("missing.db").to_str().unwrap().into();
    assert!(crate::backup_cli::run(&bad, false).is_err());
    assert_eq!(p.list().unwrap().len(), 2);
    let out = tmp.0.join("restored");
    crate::backup_cli::run(&[name, "--key".into(), key, "--out".into(), out.to_str().unwrap().into(), args[0].clone(), args[1].clone()], true).unwrap();
    let restored = rusqlite::Connection::open(out.join("keelson.db")).unwrap();
    assert_eq!(restored.query_row("SELECT COUNT(*) FROM Item", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(fs::read(out.join("files/upload")).unwrap(), b"uploaded");
}

#[test]
fn backup_reordered_missing_and_duplicated_chunks_fail() {
    let mut sealed = Vec::new();
    encrypt(Cursor::new(vec![7; 2 * 1048576 + 1]), &mut sealed, &[3; 32]).unwrap();
    let end = 45 + 5 + 1048576 + 16;
    let end2 = end + 5 + 1048576 + 16;
    let reordered = [&sealed[..45], &sealed[end..end2], &sealed[45..end], &sealed[end2..]].concat();
    let missing = [&sealed[..45], &sealed[end..]].concat();
    let duplicated = [&sealed[..end], &sealed[45..]].concat();
    for bad in [reordered, missing, duplicated, sealed[..end2].to_vec()] {
        assert!(decrypt(Cursor::new(bad), Vec::new(), &[3; 32]).is_err());
    }
}

#[test]
fn backup_archive_rejects_paths_links_duplicates_and_bad_hashes() {
    use std::io::{Read, Write};
    let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
    let src = tmp.0.join("src"); fs::create_dir(&src).unwrap();
    fs::write(src.join("keelson.db"), b"database").unwrap();
    let mut gz = Vec::new(); archive(&src, &mut gz, "test", "now", 0).unwrap();
    let mut tar = Vec::new(); flate2::read::GzDecoder::new(Cursor::new(gz)).read_to_end(&mut tar).unwrap();
    for kind in 0..4 {
        let mut bad = tar.clone();
        match kind {
            0 => { bad[..100].fill(0); bad[..10].copy_from_slice(b"../outside"); }
            1 => { bad[156] = b'2'; }
            2 => { bad.splice(0..0, tar[..1024].iter().copied()); }
            _ => { bad[512] ^= 1; }
        }
        bad[148..156].fill(b' ');
        let sum: u64 = bad[..512].iter().map(|b| *b as u64).sum();
        bad[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(&bad).unwrap();
        let dest = tmp.0.join(format!("bad{kind}")); fs::create_dir(&dest).unwrap();
        assert!(unpack(Cursor::new(gzip.finish().unwrap()), &dest).is_err());
    }
    assert!(!tmp.0.join("outside").exists());
}
