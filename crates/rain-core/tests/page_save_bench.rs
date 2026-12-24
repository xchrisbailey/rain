use std::fs;
use std::time::Instant;

use rain_core::{PagePath, Vault};
use tempfile::TempDir;

#[test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
fn benchmarks_page_save_in_5000_page_vault() {
    let tmp = TempDir::new().unwrap();
    for index in 0..5000usize {
        let folder = format!("F{}", index % 25);
        fs::create_dir_all(tmp.path().join(&folder)).unwrap();
        let links = (0..10)
            .map(|link| format!("[[Page{}]]", (index * 7 + link) % 5000))
            .collect::<Vec<_>>()
            .join(" ");
        fs::write(
            tmp.path().join(format!("{folder}/Page{index}.md")),
            format!("# Page{index}\n\nPage {index} {links}\n"),
        )
        .unwrap();
    }
    let mut vault = Vault::open(tmp.path()).unwrap();
    let target = PagePath::new("F0/Page0.md").unwrap();
    let page = vault.read_page_by_path(&target).unwrap();
    let started = Instant::now();
    vault
        .write_page(&target, page.frontmatter, page.blocks, Some(page.rev))
        .unwrap();
    let elapsed = started.elapsed();
    let db_path = tmp.path().join(".rain/index.db");
    eprintln!(
        "page save in 5000-page / 50000-link vault: {elapsed:?} (index {} bytes)",
        fs::metadata(db_path).map_or(0, |m| m.len())
    );
}
