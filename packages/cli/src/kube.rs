//! Commands that talk to the cluster: `contexts`, `doctor`, `get`.
//!
//! Output goes to stdout; decoration, progress and errors to stderr.

use std::fmt::Write as _;
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use b9s_config::Loaded;
use b9s_kube::models::{Object, Table};
use b9s_kube::{Client, Kubeconfig};

use crate::args::{ApplyArgs, Cli, GetArgs, Output};

const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const RESET: &str = "\x1b[0m";

/// The kubeconfig, or why it can't be read.
///
/// # Errors
///
/// * The kubeconfig files cannot be read or parsed
pub fn kubeconfig() -> Result<Kubeconfig> {
    Kubeconfig::load().context("loading the kubeconfig")
}

/// The context to use: `--context`, else `default_context`, else the
/// kubeconfig's current context.
fn context_name(cli: &Cli, loaded: &Loaded, config: &Kubeconfig) -> Result<String> {
    loaded
        .context_name(cli.context.as_deref(), config.current_context.as_deref())
        .ok_or_else(|| anyhow!("no context: pass --context or set current-context"))
}

/// `b9s contexts`: every context, the current one marked, with b9s's
/// settings for it.
///
/// # Errors
///
/// * The kubeconfig cannot be loaded
pub fn contexts(cli: &Cli, loaded: &Loaded, json: bool) -> Result<()> {
    let config = kubeconfig()?;
    let current = loaded.context_name(cli.context.as_deref(), config.current_context.as_deref());
    if json {
        let list: Vec<serde_json::Value> = config
            .contexts
            .iter()
            .map(|(name, context)| {
                let settings = loaded.config.context_settings(name);
                serde_json::json!({
                    "name": name,
                    "current": current.as_deref() == Some(name.as_str()),
                    "cluster": context.cluster,
                    "server": config.clusters.get(&context.cluster).map(|c| c.server.clone()),
                    "user": context.user,
                    "namespace": settings.namespace.clone().or_else(|| context.namespace.clone()),
                    "protected": settings.protected,
                    "read_only": settings.read_only,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    let mut rows = vec![vec![
        String::new(),
        "NAME".to_owned(),
        "CLUSTER".to_owned(),
        "NAMESPACE".to_owned(),
        "GUARD".to_owned(),
    ]];
    for (name, context) in &config.contexts {
        let settings = loaded.config.context_settings(name);
        let guard = match (settings.protected, settings.read_only) {
            (_, true) => "read-only",
            (true, false) => "protected",
            (false, false) => "",
        };
        rows.push(vec![
            if current.as_deref() == Some(name.as_str()) {
                "*".to_owned()
            } else {
                String::new()
            },
            name.clone(),
            context.cluster.clone(),
            settings
                .namespace
                .or_else(|| context.namespace.clone())
                .unwrap_or_default(),
            guard.to_owned(),
        ]);
    }
    print!("{}", align(&rows));
    Ok(())
}

/// `b9s doctor`: each step of reaching the cluster, timed, stopping at the
/// first failure.
///
/// # Errors
///
/// * A step fails (after it is reported)
pub async fn doctor(cli: &Cli, loaded: &Loaded) -> Result<()> {
    // The assistant's Bcode first: it needs no cluster.
    match b9s_app::assistant_bcode(&loaded.config.assistant, cli.bcode.as_deref()) {
        Ok(which) => eprintln!("  {GREEN}✓{RESET} {:<16} {which}", "assistant"),
        Err(why) => eprintln!("  {DIM}-{RESET} {:<16} {why}", "assistant"),
    }
    let overrides = b9s_kube::kubeconfig::overrides();
    if !overrides.is_empty() {
        let mut parts = Vec::new();
        if let Some(path) = &overrides.kubeconfig {
            parts.push(format!("--kubeconfig {}", path.display()));
        }
        if let Some(cluster) = &overrides.cluster {
            parts.push(format!("--cluster {cluster}"));
        }
        if let Some(user) = &overrides.user {
            parts.push(format!("--user {user}"));
        }
        eprintln!("  {DIM}-{RESET} {:<16} {}", "overrides", parts.join(" "));
    }
    let config = step("kubeconfig", || async {
        let config = kubeconfig()?;
        let files: Vec<String> = config
            .files
            .iter()
            .map(|f| f.display().to_string())
            .collect();
        let detail = format!(
            "{} context(s) from {}",
            config.contexts.len(),
            files.join(", ")
        );
        Ok((config, detail))
    })
    .await?;
    let name = context_name(cli, loaded, &config)?;
    let client = step("context", || async {
        let resolved = config.resolve(Some(&name))?;
        let auth = if resolved.user.exec.is_some() {
            let exec = resolved
                .user
                .exec
                .as_ref()
                .map_or("", |e| e.command.as_str());
            format!("exec `{exec}`")
        } else if resolved.user.token.is_some() || resolved.user.token_file.is_some() {
            "token".to_owned()
        } else if resolved.user.client_certificate.is_some()
            || resolved.user.client_certificate_data.is_some()
        {
            "client certificate".to_owned()
        } else {
            "none".to_owned()
        };
        let detail = format!(
            "{name} → cluster {} at {} as user {} (auth: {auth})",
            resolved.cluster_name, resolved.cluster.server, resolved.user_name
        );
        let client = Client::from_context(resolved)?;
        let sign_in = loaded
            .config
            .sign_in(&loaded.config.context_settings(&name));
        client.set_sign_in_command(sign_in.command);
        Ok((client, detail))
    })
    .await?;
    crate::sign_in::doctor_sso(&client);
    if client.insecure() {
        eprintln!(
            "  {RED}!{RESET} TLS verification is off for this cluster (insecure-skip-tls-verify)"
        );
    }
    step("server version", || async {
        let version = crate::sign_in::retrying(loaded, &client, || client.version()).await?;
        Ok(((), format!("{} (includes signing in)", version.git_version)))
    })
    .await?;
    let resources = step("discovery", || async {
        let resources = client.discover().await?;
        let detail = format!("{} resource kinds", resources.len());
        Ok((resources, detail))
    })
    .await?;
    step("list namespaces", || async {
        let namespaces =
            b9s_kube::discovery::find(&resources, "namespaces", &loaded.config.aliases)
                .ok_or_else(|| anyhow!("the server has no namespaces resource"))?;
        let list = client.list(namespaces, None, None, None).await?;
        Ok(((), format!("{} namespaces", list.len())))
    })
    .await?;
    eprintln!("{GREEN}b9s can reach {name}{RESET}");
    Ok(())
}

/// Whether `b9s apply` may run in `context`, by the same rules as the
/// TUI's writes: read-only refuses (the dry run too, as the TUI's preview
/// is refused), and a protected context needs its name given with
/// `--confirm-context` to write (a dry run changes nothing).
///
/// # Errors
///
/// * Why it may not
pub fn apply_guard(
    context: &str,
    read_only: Option<&str>,
    protected: bool,
    dry_run: bool,
    confirm: Option<&str>,
) -> Result<()> {
    if let Some(why) = read_only {
        bail!("{context} is read-only ({why}): nothing is applied");
    }
    if protected && !dry_run && confirm != Some(context) {
        bail!(
            "{context} is protected: pass --confirm-context {context} to apply (or --dry-run to preview)"
        );
    }
    Ok(())
}

/// `b9s apply <path>`: plan, dry-run and (unless `--dry-run`) apply,
/// through the same seam as the TUI's writes.
///
/// # Errors
///
/// * The guards refuse, the manifests cannot be read or planned, the dry
///   run is refused or conflicts, or an object fails to apply
pub async fn apply(cli: &Cli, loaded: &Loaded, args: &ApplyArgs) -> Result<()> {
    use b9s_app::writes::{self, LineTone, Write, WriteKind};
    let config = kubeconfig()?;
    let name = context_name(cli, loaded, &config)?;
    let settings = loaded.config.context_settings(&name);
    let read_only = if cli.read_only {
        Some("--read-only")
    } else if settings.read_only {
        Some("its read_only setting")
    } else {
        None
    };
    apply_guard(
        &name,
        read_only,
        settings.protected,
        args.dry_run,
        args.confirm_context.as_deref(),
    )?;
    let client = crate::sign_in::client(loaded, &config, &name)?;
    let resources = crate::sign_in::retrying(loaded, &client, || client.discover()).await?;
    let namespace = cli
        .namespace
        .clone()
        .or_else(|| settings.namespace.clone())
        .unwrap_or_else(|| client.default_namespace().to_owned());
    let path = args.path.clone();
    let targets = writes::apply_targets(&path, &resources, &namespace).map_err(|e| anyhow!(e))?;
    let write = Write {
        kind: WriteKind::Apply {
            force: args.force_conflicts,
            source: path.display().to_string(),
        },
        targets,
    };
    eprintln!("{DIM}context {name}: dry run of {}…{RESET}", write.title());
    let checked = writes::check(&client, &write).await;
    for line in &checked.lines {
        let color = match line.tone {
            LineTone::Added => GREEN,
            LineTone::Removed | LineTone::Error => RED,
            LineTone::Muted => DIM,
            LineTone::Warning => "\x1b[33m",
            LineTone::Text | LineTone::Heading => "",
        };
        println!("{color}{}{RESET}", line.text);
    }
    if let Some(blocked) = &checked.blocked {
        let hint = if checked
            .lines
            .iter()
            .any(|l| l.text.contains("conflicts with other field managers"))
        {
            " (--force-conflicts takes the fields)"
        } else {
            ""
        };
        bail!("{blocked}{hint}");
    }
    if args.dry_run {
        eprintln!("{DIM}dry run: nothing changed{RESET}");
        return Ok(());
    }
    let outcomes = writes::execute(&client, &write).await;
    let mut failed = 0;
    for outcome in &outcomes {
        match &outcome.result {
            Ok(done) => println!("{GREEN}✓{RESET} {}: {done}", outcome.label),
            Err(e) => {
                failed += 1;
                println!("{RED}✗{RESET} {}: {e}", outcome.label);
            }
        }
    }
    if failed > 0 {
        bail!("{failed} of {} failed", outcomes.len());
    }
    Ok(())
}

/// Run one doctor step, printing ✓ or ✗ with its time and detail.
async fn step<T, F, Fut>(label: &str, run: F) -> Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(T, String)>>,
{
    let started = Instant::now();
    match run().await {
        Ok((value, detail)) => {
            eprintln!(
                "  {GREEN}✓{RESET} {label:<16} {detail} {DIM}{}ms{RESET}",
                started.elapsed().as_millis()
            );
            Ok(value)
        }
        Err(e) => {
            eprintln!("  {RED}✗{RESET} {label:<16} {e:#}");
            Err(e.context(format!("{label} failed")))
        }
    }
}

/// `b9s get <resource> [name]`.
///
/// # Errors
///
/// * The cluster cannot be reached, the resource is unknown, or the request fails
pub async fn get(cli: &Cli, loaded: &Loaded, args: &GetArgs) -> Result<()> {
    let config = kubeconfig()?;
    let name = context_name(cli, loaded, &config)?;
    let client = crate::sign_in::client(loaded, &config, &name)?;
    let resources = crate::sign_in::retrying(loaded, &client, || client.discover()).await?;
    let resource = b9s_kube::discovery::find(&resources, &args.resource, &loaded.config.aliases)
        .ok_or_else(|| anyhow!("the server has no resource type `{}`", args.resource))?;
    let namespace = if !resource.namespaced || args.all_namespaces {
        None
    } else {
        Some(
            cli.namespace
                .clone()
                .or_else(|| loaded.config.context_settings(&name).namespace)
                .unwrap_or_else(|| client.default_namespace().to_owned()),
        )
    };
    let namespace = namespace.as_deref();
    let selector = args.selector.as_deref();
    let fields = args.field_selector.as_deref();

    if let Some(object) = &args.name {
        let object = client.get(resource, namespace, object).await?;
        return print_objects(&[object], args.output, true);
    }
    match args.output {
        Output::Table | Output::Wide => {
            let table = client
                .list_table(resource, namespace, selector, fields)
                .await?;
            if table.rows.is_empty() {
                eprintln!(
                    "No {} found{}.",
                    resource.plural,
                    namespace.map_or_default(|ns| format!(" in {ns}"))
                );
                return Ok(());
            }
            print!(
                "{}",
                format_table(
                    &table,
                    namespace.is_none() && resource.namespaced,
                    args.output == Output::Wide
                )
            );
            Ok(())
        }
        Output::Json | Output::Yaml | Output::Name => {
            let objects = client.list(resource, namespace, selector, fields).await?;
            print_objects(&objects, args.output, false)
        }
    }
}

fn print_objects(objects: &[Object], output: Output, single: bool) -> Result<()> {
    match output {
        Output::Name => {
            for object in objects {
                println!(
                    "{}/{}",
                    object.kind().unwrap_or_default().to_ascii_lowercase(),
                    object.name()
                );
            }
        }
        Output::Json | Output::Table | Output::Wide if single => {
            println!("{}", serde_json::to_string_pretty(&objects[0].0)?);
        }
        Output::Json | Output::Table | Output::Wide => {
            let list: Vec<&serde_json::Value> = objects.iter().map(|o| &o.0).collect();
            println!("{}", serde_json::to_string_pretty(&list)?);
        }
        Output::Yaml if single => print!("{}", b9s_yaml::to_string(&objects[0].0)),
        Output::Yaml => {
            for object in objects {
                println!("---");
                print!("{}", b9s_yaml::to_string(&object.0));
            }
        }
    }
    Ok(())
}

/// A server-side table as kubectl prints it: priority-0 columns (all with
/// `wide`), a NAMESPACE column across namespaces.
fn format_table(table: &Table, with_namespace: bool, wide: bool) -> String {
    let columns: Vec<usize> = table
        .column_definitions
        .iter()
        .enumerate()
        .filter(|(_, c)| wide || c.priority == 0)
        .map(|(i, _)| i)
        .collect();
    let mut header: Vec<String> = Vec::new();
    if with_namespace {
        header.push("NAMESPACE".to_owned());
    }
    header.extend(
        columns
            .iter()
            .map(|i| table.column_definitions[*i].name.to_ascii_uppercase()),
    );
    let mut rows = vec![header];
    for row in &table.rows {
        let mut cells = Vec::new();
        if with_namespace {
            cells.push(row.namespace().unwrap_or_default().to_owned());
        }
        cells.extend(columns.iter().map(|i| row.cell_text(*i)));
        rows.push(cells);
    }
    align(&rows)
}

/// Rows padded into columns three spaces apart, like kubectl.
fn align(rows: &[Vec<String>]) -> String {
    let count = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..count)
        .map(|i| {
            rows.iter()
                .filter_map(|r| r.get(i))
                .map(|c| c.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                line.push_str(cell);
            } else {
                let _ = write!(line, "{cell:<width$}   ", width = widths[i]);
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Refuse a selector that is obviously not one (catches `-l` typos early).
///
/// # Errors
///
/// * The selector is empty
pub fn check_selector(selector: Option<&str>) -> Result<()> {
    if selector.is_some_and(|s| s.trim().is_empty()) {
        bail!("an empty label selector selects everything; leave -l out instead");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_like_kubectl() {
        let rows = vec![
            vec!["NAME".to_owned(), "READY".to_owned(), "AGE".to_owned()],
            vec!["web-1".to_owned(), "1/1".to_owned(), "5m".to_owned()],
            vec![
                "web-long-name".to_owned(),
                "0/1".to_owned(),
                "2d".to_owned(),
            ],
        ];
        assert_eq!(
            align(&rows),
            "NAME            READY   AGE\nweb-1           1/1     5m\nweb-long-name   0/1     2d\n"
        );
    }

    #[test]
    fn tables_show_priority_zero_columns_unless_wide() {
        let table: Table = serde_json::from_value(serde_json::json!({
            "kind": "Table",
            "apiVersion": "meta.k8s.io/v1",
            "columnDefinitions": [
                {"name": "Name", "type": "string", "format": "name", "description": "", "priority": 0},
                {"name": "Node", "type": "string", "format": "", "description": "", "priority": 1}
            ],
            "rows": [{"cells": ["web-1", "node-a"], "object": {"metadata": {"name": "web-1", "namespace": "shop"}}}]
        }))
        .unwrap();
        assert_eq!(format_table(&table, false, false), "NAME\nweb-1\n");
        assert_eq!(
            format_table(&table, true, true),
            "NAMESPACE   NAME    NODE\nshop        web-1   node-a\n"
        );
    }
}

#[cfg(test)]
mod apply_tests {
    use super::apply_guard;

    #[test]
    fn apply_follows_the_write_rules() {
        assert!(apply_guard("dev", None, false, false, None).is_ok());
        let read_only = apply_guard("dev", Some("--read-only"), false, true, None).unwrap_err();
        assert!(read_only.to_string().contains("read-only"));
        let protected = apply_guard("prod", None, true, false, None).unwrap_err();
        assert!(protected.to_string().contains("--confirm-context prod"));
        assert!(apply_guard("prod", None, true, false, Some("staging")).is_err());
        assert!(apply_guard("prod", None, true, false, Some("prod")).is_ok());
        assert!(
            apply_guard("prod", None, true, true, None).is_ok(),
            "a dry run changes nothing"
        );
    }
}
