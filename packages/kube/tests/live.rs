//! A read-only smoke test against a real cluster:
//!
//! ```sh
//! B9S_LIVE_CONTEXT=<context> cargo test -p b9s_kube live -- --ignored --nocapture
//! ```
//!
//! Loads the real kubeconfig, then prints the server version, how many resources discovery
//! found, and the first rows of the pod table across all namespaces; `live_reflector` runs a
//! pod reflector across all namespaces for ten seconds and prints its updates. Only GET
//! requests (lists and watches).

use std::time::{Duration, Instant};

use b9s_kube::{Client, Kubeconfig, Reflector, ReflectorParams, ReflectorStatus};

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

#[test]
#[ignore = "talks to a real cluster; set B9S_LIVE_CONTEXT"]
fn live_reflector() {
    let Ok(context) = std::env::var("B9S_LIVE_CONTEXT") else {
        eprintln!("B9S_LIVE_CONTEXT is not set; skipping");
        return;
    };
    let config = Kubeconfig::load().expect("load kubeconfig");
    let client = Client::from_kubeconfig(&config, &context).expect("client");
    println!("context: {} ({})", client.context(), client.server());
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    runtime.block_on(async {
        let resources = client.discover().await.expect("discover");
        let pods = resources
            .iter()
            .find(|r| r.group.is_empty() && r.plural == "pods")
            .expect("pods resource")
            .clone();
        let started = Instant::now();
        let mut reflector = Reflector::spawn(client.clone(), ReflectorParams::new(pods));
        let mut updates = 0;
        let mut last_status = String::new();
        let deadline = Duration::from_secs(10);
        while let Some(remaining) = deadline.checked_sub(started.elapsed()) {
            let Ok(Some(update)) = switchy_async::time::timeout(remaining, reflector.recv()).await
            else {
                break;
            };
            updates += 1;
            let status = match &update.status {
                ReflectorStatus::Listing => "Listing".to_owned(),
                ReflectorStatus::Live => "Live".to_owned(),
                ReflectorStatus::Reconnecting {
                    attempt,
                    error,
                    retry_in,
                } => format!("Reconnecting #{attempt} in {retry_in:?}: {error}"),
                ReflectorStatus::Failed(error) => format!("Failed: {error}"),
            };
            if status != last_status {
                println!("{:>8.3?}  status {status}", started.elapsed());
                last_status = status;
            }
            println!(
                "{:>8.3?}  update #{} ({} received): {} rows, {} columns, rv {}, synced {}",
                started.elapsed(),
                update.sequence,
                updates,
                update.rows.len(),
                update.columns.len(),
                update.resource_version,
                update.synced
            );
        }
        let last = reflector.latest().expect("an update");
        println!(
            "after {:?}: {updates} updates received, {} delivered; {} pods; status {:?}",
            started.elapsed(),
            last.sequence,
            last.rows.len(),
            last.status
        );
        assert!(last.synced, "never listed");
        drop(reflector);
    });
}
