//! `iris-interop-dev sync`: bring a folder of local copies in step with the namespace, for the
//! iris-legacy-kit source-control modes where IRIS holds the truth.
//!
//! It writes the documents that have no copy yet, replaces the copies whose IRIS version moved and
//! that have no local edits, and puts IRIS's version beside the store for a copy with local edits.
//! It deletes nothing. The report goes to stdout as JSON.

use anyhow::Result;
use clap::Args;
use iris_agentic_dev_core::iris::{
    connection::IrisConnection,
    discovery::{discover_iris, IrisDiscovery},
};
use iris_agentic_dev_core::sync::{sync_dir, SyncStore};
use iris_agentic_dev_core::tools::interop::resolve_namespace;
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct SyncCommand {
    /// The sync store, relative to the project root.
    #[arg(long)]
    pub sync_store: String,
    /// The folder the copies live in, relative to the project root.
    #[arg(long, default_value = "src")]
    pub dir: String,
    /// Documents to include (repeatable): `*` any run, `?` one character, e.g. `DEMO*.mac`,
    /// `App.*.cls`. Default: every source document of the namespace.
    #[arg(long = "match")]
    pub scope: Vec<String>,
    /// Documents to leave out (repeatable), after --match.
    #[arg(long)]
    pub exclude: Vec<String>,
    /// Include the InterSystems library packages an interop or health namespace maps in (Ens*,
    /// HS.*, …), which are left out by default.
    #[arg(long)]
    pub include_libraries: bool,
    /// Report what a sync would do, reading only the listings and writing nothing.
    #[arg(long)]
    pub check: bool,
    /// The namespace, as for `hook post-edit`.
    #[arg(long)]
    pub namespace: Option<String>,
}

impl SyncCommand {
    pub async fn run(self) -> Result<()> {
        let ws_path = std::env::var("OBJECTSCRIPT_WORKSPACE").ok();
        let root: PathBuf =
            iris_agentic_dev_core::iris::workspace_config::located_config_root(ws_path.as_deref())
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
        let requested = self.namespace.as_deref();
        let explicit = iris_agentic_dev_core::iris::workspace_config::apply_workspace_config(
            None,
            ws_path.as_deref(),
            requested.unwrap_or("USER"),
        )
        .map_err(|e| anyhow::anyhow!("the workspace config could not be used ({})", e.message()))?;
        let mut iris = match discover_iris(explicit).await {
            IrisDiscovery::Found(c) => c,
            IrisDiscovery::NotFound | IrisDiscovery::Explained => {
                anyhow::bail!("no IRIS connection is configured here (.iris-agentic-dev.toml)")
            }
        };
        iris.namespace = resolve_namespace(requested, Some(&iris));
        let store_file = {
            let p = Path::new(&self.sync_store);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                root.join(p)
            }
        };
        let mut store = SyncStore::load(&store_file, &iris.base_url, &iris.namespace)
            .map_err(|e| anyhow::anyhow!(e))?;
        let client = IrisConnection::http_client()?;
        let result = sync_dir(
            &iris,
            &client,
            &mut store,
            &root,
            &self.dir,
            &iris_agentic_dev_core::sync::SyncScope {
                include: self.scope.clone(),
                exclude: self.exclude.clone(),
                skip_libraries: !self.include_libraries,
            },
            self.check,
        )
        .await;
        iris.end_session(&client).await;
        let report = result.map_err(|e| anyhow::anyhow!(e))?;
        if !self.check {
            store.save().map_err(|e| anyhow::anyhow!(e))?;
        }
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(())
    }
}
