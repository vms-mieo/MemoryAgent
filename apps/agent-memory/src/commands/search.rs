use clap::Args;
use std::path::PathBuf;

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(long, help = "Project path or id; leave out to search every project")]
    pub project: Option<String>,
    #[arg(long)]
    pub query: String,
    #[arg(long, default_value_t = 5)]
    pub limit: u32,
}

pub fn run(
    home: Option<PathBuf>,
    args: SearchArgs,
    as_json: bool,
) -> Result<(), lam_core::LamError> {
    let (mut conn, _) = crate::commands::open_existing(&home)?;
    let now = chrono::Utc::now();
    let limit = (args.limit as usize).clamp(1, 20);
    let grouped = match &args.project {
        Some(reference) => {
            let project = lam_storage::resolve_ref(&mut conn, reference, now, false)?;
            lam_retrieval::multi_search(&conn, &project.id, &args.query, limit, now)?
        }
        None => lam_retrieval::search_everywhere(&conn, &args.query, limit, now)?,
    };
    if as_json {
        let render = |items: &[lam_retrieval::UnifiedHit]| {
            items
                .iter()
                .map(|hit| {
                    serde_json::json!({
                        "id": hit.id,
                        "kind": hit.kind.as_str(),
                        "title": hit.title,
                        "snippet": hit.snippet,
                        "source": hit.source_ref,
                        "rank": hit.rank,
                    })
                })
                .collect::<Vec<_>>()
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "memories": render(&grouped.memories),
                "episodes": render(&grouped.episodes),
                "vault": render(&grouped.vault),
                "graph": render(&grouped.graph),
            }))
            .unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        for (heading, hits) in [
            ("memories", &grouped.memories),
            ("episodes", &grouped.episodes),
            ("vault", &grouped.vault),
            ("graph", &grouped.graph),
        ] {
            println!("== {heading} ==");
            for hit in hits {
                println!("{}", hit_line(hit));
            }
        }
    }
    Ok(())
}

const SHORT_ID_CHARS: usize = 8;

fn hit_line(hit: &lam_retrieval::UnifiedHit) -> String {
    let id: String = hit.id.chars().take(SHORT_ID_CHARS).collect();
    let title = hit.title.lines().next().unwrap_or_default();
    let snippet = hit.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- [{id}] {title}: {snippet} ({})", hit.source_ref)
}
