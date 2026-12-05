//! `xtranslate survey` — S0 corpus syntax survey (former `js2rust survey`):
//! expressions, builtins, interweave points into a subset inventory, as a
//! markdown report (stdout when `--out` is omitted).

use clap::Parser;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// The `survey` flags (same surface as the former `js2rust survey`).
#[derive(Parser)]
#[command(
    name = "xtranslate-survey",
    about = "S0 corpus syntax survey into a markdown inventory"
)]
pub(super) struct Cli {
    /// Path to js2rust.toml (default: ./js2rust.toml).
    #[arg(long, default_value = "js2rust.toml")]
    config: PathBuf,
    /// Output path for the markdown inventory (default: stdout).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Corpus files (compile-relative paths like `js/realname.js`) to
    /// EXCLUDE, mirroring the semantic-review verdict. Repeatable; pass
    /// `--exclude ""` to survey the unparsed whole corpus.
    #[arg(long = "exclude", value_name = "REL_PATH")]
    excludes: Vec<String>,
}

pub fn main_try(rest: &[String]) -> Result<(), String> {
    let cli = Cli::try_parse_from(
        std::iter::once("xtranslate survey").chain(rest.iter().map(String::as_str)),
    )
    .map_err(|e| e.to_string())?;
    run(&cli.config, cli.out.as_deref(), &cli.excludes).map_err(|e| format!("survey error: {e}"))
}

/// S0 corpus syntax survey. Exclusions come from the CLI; the report has
/// two views (full census + the projected subset) and a diff section for
/// what the exclusion removes, printed after the main tables.
fn run(
    config: &std::path::Path,
    out: Option<&std::path::Path>,
    excludes: &[String],
) -> Result<(), String> {
    let cfg = js2rust::TranslateConfig::load(config).map_err(|e| format!("config error: {e}"))?;
    let base_dir = config
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // Corpus enumeration mirrors init::collect_surface (compile-side dirs).
    let corpus = cfg.resolve(&base_dir, &cfg.corpus.root);
    if let Some(restored) = js2rust::corpus_archive::prepare_corpus(
        &corpus,
        &cfg.corpus.root,
        cfg.corpus.restore_archive,
    )
    .map_err(|e| format!("corpus prepare: {e}"))?
    {
        println!(
            "corpus restore: {} files from {}",
            restored.files,
            restored.zip.display()
        );
    }
    let mut files: Vec<(String, String)> = Vec::new();
    for dir in ["js", "routes", "func"] {
        let full = corpus.join(dir);
        let Ok(entries) = std::fs::read_dir(&full) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("js") {
                continue;
            }
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let rel = format!("{dir}/{name}");
            let src =
                std::fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
            files.push((rel, src));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let excluded: BTreeSet<String> = excludes.iter().filter(|s| !s.is_empty()).cloned().collect();
    let full = js2rust::semantic_survey::survey_files(&files).map_err(|errs| {
        format!(
            "corpus parse failures (must be zero): {}",
            errs.iter()
                .map(|(f, e)| format!("{f}: {e}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    })?;
    let subset = full.projection(&|f| !excluded.contains(f));
    let dropped = js2rust::semantic_survey::diff_exclusions(&full, &|f| !excluded.contains(f));

    let mut md = String::new();
    md.push_str("# 语义子集清单（SEMANTIC SUBSET — S0 普查）\n\n");
    md.push_str("> 生成自 `xtranslate survey`；排除集：");
    if excluded.is_empty() {
        md.push_str("（无）");
    } else {
        let list: Vec<String> = excluded.iter().cloned().collect();
        md.push_str(&list.join(", "));
    }
    md.push_str("\n\n");
    md.push_str(&js2rust::semantic_survey::render_markdown(
        &full,
        "全语料普查（census，含未排除文件作为对照）",
    ));
    md.push_str(&js2rust::semantic_survey::render_markdown(
        &subset,
        "验证子集投影（验证范围；只 S1/S2/S3 对账以此为准确）",
    ));
    // Wording is the historical "差分" (old-repo doc and the corpus-side
    // sync pin both use it); the 0.5.0 flat-repo migration had regressed it
    // to "差异", which broke the committed doc's pin the first time the
    // corpus regenerated SEMANTIC_SUBSET.md with this renderer.
    md.push_str("## 排除集差分（exclusion diff）\n\n");
    md.push_str("> 空集为空 → 排除对验证范围无损。非空项在语言修复后重新收录。\n\n");
    md.push_str("| key | dropped count |\n|---|---:|\n");
    for (k, n) in &dropped {
        md.push_str(&format!("| `{k}` | {n} |\n"));
    }
    if dropped.is_empty() {
        md.push_str("| (empty — exclusion is subset-neutral) | 0 |\n");
    }

    match out {
        Some(path) => {
            std::fs::write(path, md.as_bytes())
                .map_err(|e| format!("write {}: {e}", path.display()))?;
            println!(
                "survey: {} files censored, {} keys in subset, {} dropped by exclusion; wrote {}",
                full.files().len(),
                subset.expressions.len()
                    + subset.calls.len()
                    + subset.method_calls.len()
                    + subset.interweave.len(),
                dropped.len(),
                path.display()
            );
        }
        None => print!("{md}"),
    }
    Ok(())
}
