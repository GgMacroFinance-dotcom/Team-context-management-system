//! `tcms-evals`：给模型看的文字的评测（`docs/ade-context.md` 4.7）。用法见 `evals/README.md`。
//!
//! 要调真实的模型，花钱，不进 CI。开跑前问维护者用哪个模型、额度多少（`CLAUDE.md` 第 3 条）。
//! 模型接口的地址、型号、密钥只从环境变量读：`TCMS_EVAL_BASE_URL`、`TCMS_EVAL_MODEL`（或 `--model`）、
//! `TCMS_EVAL_API_KEY`。数据库是 `TCMS_DATABASE_URL`，每次跑建一个临时 schema，跑完删掉。

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tcms_evals::case::{MAX_STEPS, load_cases};
use tcms_evals::grade::Verdict;
use tcms_evals::report::{RESULTS_FILE, RecordHead, SUMMARY_FILE, Summary, load_baseline, tally};
use tcms_evals::sandbox::Settings;
use tcms_evals::{ModelClient, ModelConfig, RunContext, run_case};

#[derive(Parser)]
#[command(
    name = "tcms-evals",
    version,
    about = "给模型看的文字（包头、INSTRUCTIONS、工具描述）的评测：起真实的 tcms serve --stdio，接 OpenAI 兼容的模型跑用例、判分。要花钱，开跑前问维护者。"
)]
struct Cli {
    /// 结果写到这个目录：每跑一次一行的 results.jsonl 和给人看的 summary.md。已经有结果的目录不覆盖。
    #[arg(long, required_unless_present = "list")]
    out: Option<PathBuf>,
    /// 型号。不写时读环境变量 TCMS_EVAL_MODEL。
    #[arg(long)]
    model: Option<String>,
    /// 只跑这几例（用例 id，逗号隔开）。
    #[arg(long = "case", value_delimiter = ',')]
    cases: Vec<String>,
    /// 每例跑几次，过半失败算失败。
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=20))]
    samples: u32,
    /// 和之前的结果比：之前的 --out 目录，或者里面的 results.jsonl。要是同一个模型。
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// 用例目录。
    #[arg(long, default_value = "evals/cases")]
    cases_dir: PathBuf,
    /// tcms 可执行文件。不写时用和 tcms-evals 同一个目录下的 tcms，再没有就从 PATH 找。
    #[arg(long, env = "TCMS_BIN")]
    tcms: Option<PathBuf>,
    /// 温度。不写时不传，用提供方的默认值。
    #[arg(long)]
    temperature: Option<f64>,
    /// 只列出用例（读的时候查一遍写得对不对），不调模型，不连数据库。
    #[arg(long)]
    list: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("出错了：{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn find_tcms(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    let name = format!("tcms{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(&name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(name)
}

async fn run(cli: Cli) -> Result<ExitCode> {
    let mut cases = load_cases(&cli.cases_dir)?;
    if !cli.cases.is_empty() {
        let known: Vec<&str> = cases.iter().map(|c| c.id.as_str()).collect();
        for id in &cli.cases {
            if !known.contains(&id.as_str()) {
                bail!("没有这例：{id}（有的：{}）", known.join("、"));
            }
        }
        cases.retain(|c| cli.cases.contains(&c.id));
    }
    if cli.list {
        for c in &cases {
            let mut tags = Vec::new();
            if c.control {
                tags.push("对照".to_owned());
            }
            if !c.requires.is_empty() {
                let r: Vec<&str> = c.requires.iter().map(|r| r.name()).collect();
                tags.push(format!("要 {}", r.join("、")));
            }
            println!(
                "{}{}：{}",
                c.id,
                if tags.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", tags.join("，"))
                },
                c.tests.trim()
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let Some(out) = cli.out else {
        bail!("要给 --out");
    };
    std::fs::create_dir_all(&out).with_context(|| format!("建目录 {}", out.display()))?;
    let results_path = out.join(RESULTS_FILE);
    if results_path.exists() {
        bail!("{} 已经有结果了，换一个目录", results_path.display());
    }
    // 花钱之前把能查的都查了：基线读得了、模型的设置齐了、数据库的地址有了。
    let baseline = cli.baseline.as_deref().map(load_baseline).transpose()?;
    let model = ModelClient::new(ModelConfig::from_env(cli.model, cli.temperature)?)?;
    let database_url = match std::env::var("TCMS_DATABASE_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            bail!("没有设环境变量 TCMS_DATABASE_URL（PostgreSQL 连接串，每次跑建一个临时 schema）")
        }
    };
    let samples = cli.samples as usize;
    let ctx = RunContext {
        settings: Settings {
            tcms_bin: find_tcms(cli.tcms),
            database_url,
        },
        model,
        samples,
    };
    let max_steps = cases.iter().map(|c| c.max_steps).max().unwrap_or(MAX_STEPS);
    eprintln!(
        "评测 {} 例，每例 {samples} 次，每轮最多问模型 {max_steps} 次；模型 {}。会调真实的模型接口，要花钱。",
        cases.len(),
        ctx.model.model()
    );

    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&results_path)
        .with_context(|| format!("建 {}", results_path.display()))?;
    let mut records = Vec::new();
    for case in &cases {
        let mut write = |r: &tcms_evals::Record| -> Result<()> {
            serde_json::to_writer(&mut file, r)?;
            file.write_all(b"\n")?;
            file.flush()?;
            eprintln!(
                "{} 第 {} 次：{}{}",
                r.case,
                r.sample,
                r.status.label(),
                r.reason
                    .as_deref()
                    .map(|x| format!("（{}）", x.lines().next().unwrap_or("")))
                    .unwrap_or_default()
            );
            Ok(())
        };
        records.extend(run_case(case, &ctx, &mut write).await?);
    }

    let summary = Summary {
        records: &records,
        samples,
        date: tcms_core::utc_today(),
        baseline: baseline
            .as_ref()
            .map(|(path, recs)| (path.as_path(), recs.as_slice())),
    }
    .markdown();
    let summary_path = out.join(SUMMARY_FILE);
    std::fs::write(&summary_path, &summary)
        .with_context(|| format!("写 {}", summary_path.display()))?;

    let heads: Vec<RecordHead> = records.iter().map(RecordHead::from).collect();
    let t = tally(&heads);
    for (case, c) in &t {
        println!("{case}：{}（{}/{}）", c.verdict.label(), c.pass, c.runs);
    }
    println!(
        "结果：{}，汇总：{}",
        results_path.display(),
        summary_path.display()
    );
    let bad = t
        .values()
        .any(|c| matches!(c.verdict, Verdict::Fail | Verdict::Error));
    Ok(if bad {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
