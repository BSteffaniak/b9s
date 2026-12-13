//! A read-only smoke test against a real cluster:
//!
//! ```sh
//! B9S_LIVE_CONTEXT=<context> cargo test -p b9s_kube live -- --ignored --nocapture
//! ```
//!
//! Loads the real kubeconfig, then prints the server version, how many resources discovery
//! found, and the first rows of the pod table across all namespaces; `live_reflector` runs a
//! pod reflector across all namespaces for ten seconds and prints its updates; `live_logs`
//! follows one running pod's log for five seconds and prints line counts and lengths (never
//! the lines); `live_metrics` prints node and pod metrics counts. Only GET requests (lists,
//! watches, logs, metrics): no exec, port-forward or write runs against a real cluster.

use std::time::{Duration, Instant};

use b9s_kube::{
    Client, Kubeconfig, LogOptions, Reflector, ReflectorParams, ReflectorStatus, builtin,
};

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

/// A client for `B9S_LIVE_CONTEXT`, refusing contexts that look like production.
fn live_client() -> Option<Client> {
    let Ok(context) = std::env::var("B9S_LIVE_CONTEXT") else {
        eprintln!("B9S_LIVE_CONTEXT is not set; skipping");
        return None;
    };
    assert!(
        !context.to_ascii_lowercase().contains("prod"),
        "refusing to run live tests against `{context}`"
    );
    let config = Kubeconfig::load().expect("load kubeconfig");
    let client = Client::from_kubeconfig(&config, &context).expect("client");
    println!("context: {} ({})", client.context(), client.server());
    Some(client)
}

#[test]
#[ignore = "talks to a real cluster; set B9S_LIVE_CONTEXT"]
fn live_logs() {
    let Some(client) = live_client() else {
        return;
    };
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    runtime.block_on(async {
        let running = client
            .list(&builtin::pods(), None, None, Some("status.phase=Running"))
            .await
            .expect("list running pods");
        let Some(pod) = running
            .iter()
            .find(|p| p.namespace() == Some("default"))
            .or_else(|| running.first())
        else {
            println!("no running pod; nothing to follow");
            return;
        };
        let namespace = pod.namespace().unwrap_or("default").to_owned();
        let container = pod
            .str_at("/spec/containers/0/name")
            .map(str::to_owned);
        println!(
            "following pod {}/{} container {} ({} running pods)",
            namespace,
            pod.name(),
            container.as_deref().unwrap_or("-"),
            running.len()
        );
        let options = LogOptions {
            container,
            follow: true,
            timestamps: true,
            tail_lines: Some(5),
            ..LogOptions::default()
        };
        let started = Instant::now();
        let mut stream = client
            .logs(&namespace, pod.name(), &options)
            .await
            .expect("open log");
        println!("opened in {:?}", started.elapsed());
        let (mut lines, mut bytes, mut stamped, mut longest, mut truncated) = (0, 0, 0, 0, 0);
        let deadline = Duration::from_secs(5);
        while let Some(remaining) = deadline.checked_sub(started.elapsed()) {
            match switchy_async::time::timeout(remaining, stream.next()).await {
                Ok(Some(Ok(line))) => {
                    lines += 1;
                    bytes += line.text.len();
                    longest = longest.max(line.text.len());
                    stamped += usize::from(line.timestamp.is_some());
                    truncated += usize::from(line.truncated);
                }
                Ok(Some(Err(e))) => {
                    println!("stream error: {e}");
                    break;
                }
                Ok(None) => {
                    println!("stream ended");
                    break;
                }
                Err(_) => break,
            }
        }
        println!(
            "after {:?}: {lines} lines, {bytes} bytes, longest {longest}, {stamped} with timestamps, {truncated} truncated",
            started.elapsed()
        );
    });
}

#[test]
#[ignore = "talks to a real cluster; set B9S_LIVE_CONTEXT"]
fn live_metrics() {
    let Some(client) = live_client() else {
        return;
    };
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    runtime.block_on(async {
        let started = Instant::now();
        match client.node_metrics().await.expect("node metrics") {
            None => println!("node metrics not available"),
            Some(nodes) => {
                let cpu: i128 = nodes.iter().map(|n| n.cpu.nanos()).sum();
                let memory: i128 = nodes.iter().map(|n| n.memory.nanos()).sum();
                println!(
                    "{} nodes in {:?}: total cpu {}m, memory {}Mi, {} with timestamps",
                    nodes.len(),
                    started.elapsed(),
                    cpu / 1_000_000,
                    memory / 1_000_000_000 / (1 << 20),
                    nodes.iter().filter(|n| n.timestamp.is_some()).count()
                );
            }
        }
        let started = Instant::now();
        match client.pod_metrics(None).await.expect("pod metrics") {
            None => println!("pod metrics not available"),
            Some(pods) => println!(
                "{} pods, {} containers in {:?}",
                pods.len(),
                pods.iter().map(|p| p.containers.len()).sum::<usize>(),
                started.elapsed()
            ),
        }
    });
}
