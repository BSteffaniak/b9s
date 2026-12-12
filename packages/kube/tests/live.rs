//! A read-only smoke test against a real cluster:
//!
//! ```sh
//! B9S_LIVE_CONTEXT=<context> cargo test -p b9s_kube live -- --ignored --nocapture
//! ```
//!
//! Loads the real kubeconfig, then prints the server version, how many resources discovery
//! found, and the first rows of the pod table across all namespaces. Only GET requests.

use b9s_kube::{Client, Kubeconfig};

#[test]
#[ignore = "talks to a real cluster; set B9S_LIVE_CONTEXT"]
fn live_smoke() {
    let Ok(context) = std::env::var("B9S_LIVE_CONTEXT") else {
        eprintln!("B9S_LIVE_CONTEXT is not set; skipping");
        return;
    };
    let config = Kubeconfig::load().expect("load kubeconfig");
    let client = Client::from_kubeconfig(&config, &context).expect("client");
    println!("context: {} ({})", client.context(), client.server());
    if client.insecure() {
        println!("WARNING: insecure-skip-tls-verify is set");
    }
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    runtime.block_on(async {
        let started = std::time::Instant::now();
        let version = client.version().await.expect("version");
        println!(
            "server version: {} ({}) in {:?}",
            version.git_version,
            version.platform,
            started.elapsed()
        );

        let started = std::time::Instant::now();
        let resources = client.discover().await.expect("discover");
        println!(
            "discovered {} resources in {:?}",
            resources.len(),
            started.elapsed()
        );

        let pods = resources
            .iter()
            .find(|r| r.group.is_empty() && r.plural == "pods")
            .expect("pods resource");
        let started = std::time::Instant::now();
        let table = client
            .list_table(pods, None, None, None)
            .await
            .expect("list pods");
        println!("{} pods in {:?}", table.rows.len(), started.elapsed());
        let columns: Vec<_> = table
            .column_definitions
            .iter()
            .enumerate()
            .filter(|(_, c)| c.priority == 0)
            .collect();
        println!(
            "NAMESPACE\t{}",
            columns
                .iter()
                .map(|(_, c)| c.name.to_uppercase())
                .collect::<Vec<_>>()
                .join("\t")
        );
        for row in table.rows.iter().take(10) {
            println!(
                "{}\t{}",
                row.namespace().unwrap_or("-"),
                columns
                    .iter()
                    .map(|(i, _)| row.cell_text(*i))
                    .collect::<Vec<_>>()
                    .join("\t")
            );
        }
    });
}
