//! Local stdio MCP. The operator pins a job or saved project at launch. A client cannot
//! change paths, send mappings, publish files, or open a network connection.
use erp_flow_core::{Job, Stats, audit, run, validate};
use erp_migration_connectors::pipeline::legacy;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const MAX_FRAME: u64 = 64 * 1024;
const MAX_JOB: u64 = 4 * 1024 * 1024;
const MAX_WORKFLOWS: usize = 128;
const TOOLS: [(&str, &str); 3] = [
    (
        "studio_describe",
        "Inspect the pinned execution order, target model and field transforms without reading source rows.",
    ),
    (
        "studio_validate",
        "Dry-run the pinned CSV pipeline. Stops on the first invalid record. No export or ERP access.",
    ),
    (
        "studio_audit",
        "Count accepted, filtered and rejected records. Returns bounded diagnostic samples without source values. Check rejected before export.",
    ),
];

const CHECKPOINT: &str = "studio_checkpoint";

pub fn serve(path: &Path, checkpoint: Option<&Path>) -> Result<(), String> {
    let mut project = Project::open(path)?;
    if let Some(file) = checkpoint {
        project.pin_checkpoint(file)?;
    }
    session(&project, io::stdin().lock(), io::stdout())
        .map_err(|_| "Studio MCP transport closed".to_owned())
}

struct Project {
    workflows: Vec<Workflow>,
    manifest: bool,
    checkpoint: Option<PathBuf>,
}

struct Workflow {
    job: Job,
    root: PathBuf,
    steps: Vec<Value>,
}

impl Project {
    fn open(path: &Path) -> Result<Self, String> {
        let mut budget = MAX_JOB;
        let manifest = path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.ends_with(".studio.json"));
        let mut workflows = Vec::new();
        if manifest {
            let project = erp_flow_core::project::Project::load(path)
                .map_err(|_| "Cannot open the saved Studio project")?;
            if !(1..=MAX_WORKFLOWS).contains(&project.workflows.len()) {
                return Err("A Studio MCP project must contain 1 to 128 workflows".into());
            }
            for index in 0..project.workflows.len() {
                let file = project
                    .resolve(path, index)
                    .map_err(|_| "Check the workflow paths in the saved project")?;
                workflows.push(Workflow::open(&file, &mut budget, true)?);
            }
        } else {
            workflows.push(Workflow::open(path, &mut budget, false)?);
        }
        Ok(Self {
            workflows,
            manifest,
            checkpoint: None,
        })
    }

    fn pin_checkpoint(&mut self, file: &Path) -> Result<(), String> {
        let invalid = "Expected an absolute path to a regular checkpoint file";
        if !file.is_absolute() || !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(invalid.into());
        }
        self.checkpoint = Some(file.canonicalize().map_err(|_| invalid)?);
        Ok(())
    }

    fn inspect_checkpoint(&self, cancel: &AtomicBool) -> Result<Value, String> {
        let path = self.checkpoint.as_ref().ok_or("Missing checkpoint")?;
        if path.canonicalize().as_ref().ok() != Some(path) {
            return Err("Checkpoint path changed".into());
        }
        let totals = legacy::inspect_with_cancel(path, cancel)?;
        Ok(json!({"blocked":totals.blocked(),"counts":totals}))
    }

    fn tools(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        TOOLS.into_iter().chain(self.checkpoint.is_some().then_some((
            CHECKPOINT,
            "Inspect the operator-pinned checkpoint. Returns aggregate counts and blockers only. This does not authorize replay.",
        )))
    }

    fn needs_workflow(&self, tool: &str) -> bool {
        self.manifest && matches!(tool, "studio_validate" | "studio_audit")
    }

    fn describe(&self) -> Value {
        if !self.manifest {
            let w = &self.workflows[0];
            return json!({"version":w.job.version,"steps":w.steps,"readOnly":true});
        }
        let entries: Vec<_> = self
            .workflows
            .iter()
            .enumerate()
            .map(|(index, w)| json!({"workflow":index+1,"version":w.job.version,"steps":w.steps}))
            .collect();
        json!({"version":1,"workflows":entries,"readOnly":true})
    }

    // The wire protocol uses one-based ordinals. Never accept a filename,
    // mapping override or implicit first workflow in project mode.
    fn select(&self, tool: &str, args: Option<&Value>) -> Option<usize> {
        if !self.needs_workflow(tool) {
            return args
                .is_none_or(|a| a.as_object().is_some_and(|m| m.is_empty()))
                .then_some(0);
        }
        let args = args?.as_object()?;
        let index = usize::try_from(args.get("workflow")?.as_u64()?)
            .ok()?
            .checked_sub(1)?;
        (args.len() == 1 && index < self.workflows.len()).then_some(index)
    }
}

impl Workflow {
    fn open(path: &Path, budget: &mut u64, manifest: bool) -> Result<Self, String> {
        let inaccessible = "Expected regular Studio job files within the 4 MiB total limit";
        let limit = if manifest {
            (*budget).min(1024 * 1024)
        } else {
            *budget
        };
        let meta = path.symlink_metadata().map_err(|_| inaccessible)?;
        if !meta.is_file() || meta.len() > limit {
            return Err(inaccessible.into());
        }
        let path = path.canonicalize().map_err(|_| inaccessible)?;
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|f| f.take(limit + 1).read_to_end(&mut bytes))
            .map_err(|_| inaccessible)?;
        if bytes.len() as u64 > limit {
            return Err(inaccessible.into());
        }
        *budget -= bytes.len() as u64;
        let job: Job = serde_json::from_slice(&bytes).map_err(|_| "Invalid Studio job JSON")?;
        let order = validate(&job).map_err(|_| "Check the job graph and mapping in Studio")?;
        let nodes: BTreeMap<_, _> = job.nodes.iter().map(|n| (n.id, n)).collect();
        // Only validated identifiers and enum transforms. Never echo job labels,
        // source headings, filter literals, defaults, or filenames.
        let mut steps = Vec::new();
        for id in order {
            let n = nodes[&id];
            let mut step = json!({"id":id,"kind":n.kind});
            if let Some(mapping) = &n.mapping {
                let fields: Vec<_> = mapping
                    .fields
                    .iter()
                    .map(|f| {
                        json!({
                            "target":f.target,"required":f.required,"transform":f.transform,
                            "hasDefault":!f.fallback.is_empty(),"constant":f.source.is_empty()
                        })
                    })
                    .collect();
                step["target"] = json!({"module":mapping.module,"model":n.key,"fields":fields});
            }
            steps.push(step);
        }
        Ok(Self {
            steps,
            root: path.parent().ok_or(inaccessible)?.to_owned(),
            job,
        })
    }

    fn scan(
        &self,
        tool: &str,
        progress: impl FnMut(&Stats),
        cancel: &AtomicBool,
    ) -> Result<Value, String> {
        // A project subdirectory may have been replaced by a symlink since launch.
        if self.root.canonicalize().as_ref().ok() != Some(&self.root) {
            return Err("Workflow directory changed".into());
        }
        let mut failures = Vec::new();
        let (stats, rejected) = match tool {
            "studio_validate" => (run(&self.job, &self.root, true, progress, cancel)?, 0),
            "studio_audit" => {
                let report = audit(&self.job, &self.root, progress, cancel)?;
                for item in report.samples.into_iter().take(20) {
                    failures.push(json!({"row":item.row,"node":item.node,"reason":item.reason}));
                }
                (report.stats, report.rejected)
            }
            _ => return Err("Unknown tool".into()),
        };
        Ok(
            json!({"read":stats.read,"accepted":stats.written,"filtered":stats.filtered,
            "rejected":rejected,"valid":rejected==0,"dryRun":true,"perNode":stats.per_node,"samples":failures}),
        )
    }
}

fn tools(project: &Project) -> Value {
    let entries: Vec<_> = project
        .tools()
        .map(|(name, description)| {
            let mut schema = json!({"type":"object","properties":{},"additionalProperties":false});
            if project.needs_workflow(name) {
                schema["required"] = json!(["workflow"]);
                schema["properties"]["workflow"] = json!({
                    "type":"integer","minimum":1,"maximum":project.workflows.len(),
                    "description":"Workflow number returned by studio_describe."
                });
            }
            json!({
                "name":name,"description":description,
                "inputSchema":schema,
                "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}
            })
        })
        .collect();
    json!({"tools":entries})
}

fn response(id: &Value, modern: bool, mut result: Value) -> Value {
    if modern {
        result["resultType"] = json!("complete");
    }
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn identifier(v: &Value) -> bool {
    v.is_string() || v.is_i64() || v.is_u64()
}

struct Call {
    id: Value,
    tool: &'static str,
    index: usize,
    modern: bool,
    token: Option<Value>,
    cancel: Arc<AtomicBool>,
}

struct Channel<W> {
    writer: W,
    pending: Vec<(Value, Arc<AtomicBool>)>,
}

impl<W: Write> Channel<W> {
    fn send(&mut self, value: Value) -> io::Result<()> {
        writeln!(self.writer, "{value}")?;
        self.writer.flush()
    }

    fn receive(
        &mut self,
        project: &Project,
        v: Value,
        initialized: &mut bool,
        queue: &SyncSender<Call>,
    ) -> io::Result<()> {
        let id = &v["id"];
        let Some(method) = v["method"].as_str().filter(|_| v["jsonrpc"] == "2.0") else {
            return self.send(error(&Value::Null, -32600, "Invalid request"));
        };
        let params = &v["params"];
        if v.get("id").is_none() {
            if method == "notifications/cancelled"
                && let Some((_, flag)) = self
                    .pending
                    .iter()
                    .find(|(key, _)| key == &params["requestId"])
            {
                flag.store(true, Ordering::Relaxed);
            }
            return Ok(());
        }
        if !identifier(id) || self.pending.iter().any(|(key, _)| key == id) {
            return self.send(error(&Value::Null, -32600, "Invalid or pending request ID"));
        }
        let invalid = || error(id, -32602, "Invalid parameters");
        if v.get("params").is_some() && !params.is_object() {
            return self.send(invalid());
        }
        let meta = &params["_meta"];
        let modern = meta.get(VERSION).is_some();
        let versions = [MODERN, LEGACY[0], LEGACY[1]];
        let info = json!({"name":"erp-migration-studio","version":env!("CARGO_PKG_VERSION")});
        if modern {
            if !meta[VERSION].is_string() || !meta[CAPABILITIES].is_object() {
                return self.send(invalid());
            }
            if meta[VERSION] != MODERN {
                let mut e = error(id, -32022, "Unsupported protocol version");
                e["error"]["data"] = json!({"supported":versions,"requested":meta[VERSION]});
                return self.send(e);
            }
        } else if method == "initialize" && !*initialized {
            let Some(preferred) = params["protocolVersion"].as_str() else {
                return self.send(invalid());
            };
            let version = if LEGACY.contains(&preferred) {
                preferred
            } else {
                LEGACY[0]
            };
            *initialized = true;
            return self.send(response(
                id,
                false,
                json!({
                    "protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":info
                }),
            ));
        } else if !*initialized && method != "ping" {
            return self.send(error(
                id,
                -32602,
                "Initialize first or provide MCP request metadata",
            ));
        }
        let result = match method {
            "ping" => json!({}),
            "server/discover" if modern => json!({
                "supportedVersions":versions,"capabilities":{"tools":{}},
                "_meta":{"io.modelcontextprotocol/serverInfo":info}
            }),
            "tools/list" if params.get("cursor").is_none() => tools(project),
            "tools/list" => return self.send(invalid()),
            "tools/call" => {
                let Some((tool, _)) = project.tools().find(|(name, _)| params["name"] == *name)
                else {
                    return self.send(error(id, -32602, "Unknown Studio tool"));
                };
                let token = meta.get("progressToken");
                let Some(index) = project.select(tool, params.get("arguments")) else {
                    return self.send(error(
                        id,
                        -32602,
                        "Invalid arguments. Check the tool input schema.",
                    ));
                };
                if params.as_object().is_none_or(|m| {
                    m.keys()
                        .any(|k| !matches!(k.as_str(), "name" | "arguments" | "_meta"))
                }) || token.is_some_and(|t| !identifier(t))
                {
                    return self.send(invalid());
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let call = Call {
                    id: id.clone(),
                    tool,
                    index,
                    modern,
                    token: token.cloned(),
                    cancel: cancel.clone(),
                };
                if queue.try_send(call).is_err() {
                    return self.send(error(id, -32603, "Studio scan queue is full"));
                }
                self.pending.push((id.clone(), cancel));
                return Ok(());
            }
            _ => return self.send(error(id, -32601, "Method not found")),
        };
        self.send(response(id, modern, result))
    }
}

fn execute(project: &Project, call: Call, channel: &Mutex<Channel<impl Write>>) -> io::Result<()> {
    let mut last = Instant::now();
    let mut rows = 0;
    let progress = |stats: &Stats| {
        if let Some(token) = &call.token
            && stats.read > rows
            && last.elapsed() >= Duration::from_millis(500)
        {
            let mut ch = channel.lock().unwrap();
            if !call.cancel.load(Ordering::Relaxed) {
                let update = json!({"jsonrpc":"2.0","method":"notifications/progress",
                    "params":{"progressToken":token,"progress":stats.read,"message":"Records read"}});
                if ch.send(update).is_err() {
                    call.cancel.store(true, Ordering::Relaxed);
                }
            }
            rows = stats.read;
            last = Instant::now();
        }
    };
    let result = if call.tool == "studio_describe" {
        Ok(project.describe())
    } else if call.tool == CHECKPOINT {
        project.inspect_checkpoint(&call.cancel)
    } else {
        project.workflows[call.index]
            .scan(call.tool, progress, &call.cancel)
            .map(|mut result| {
                if project.manifest {
                    result["workflow"] = json!(call.index + 1);
                }
                result
            })
    };
    let mut ch = channel.lock().unwrap();
    ch.pending.retain(|(id, _)| id != &call.id);
    if call.cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let body = match result {
        Ok(data) => {
            json!({"isError":false,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
        }
        Err(_) if call.tool == CHECKPOINT => json!({"isError":true,"content":[{"type":"text",
            "text":"Checkpoint inspection failed. Review the pinned evidence in Studio."}]}),
        Err(_) => json!({"isError":true,"content":[{"type":"text",
            "text":"Scan failed. Use studio_audit to check records, then inspect the local input and mapping in Studio."}]}),
    };
    ch.send(response(&call.id, call.modern, body))
}

// One worker owns all scans. Keep the stdio loop available for pings and
// cancellation even during a multi-million-record audit. No unbounded queue.
fn session(
    project: &Project,
    mut input: impl BufRead,
    writer: impl Write + Send,
) -> io::Result<()> {
    let channel = Mutex::new(Channel {
        writer,
        pending: vec![],
    });
    let (tx, rx) = sync_channel(4);
    std::thread::scope(|scope| {
        let shared = &channel;
        let worker = scope.spawn(move || -> io::Result<()> {
            for call in rx {
                execute(project, call, shared)?;
            }
            Ok(())
        });
        let mut initialized = false;
        let mut frame = Vec::new();
        loop {
            frame.clear();
            let size = input
                .by_ref()
                .take(MAX_FRAME + 1)
                .read_until(b'\n', &mut frame)?;
            if size == 0 {
                break;
            }
            if size as u64 > MAX_FRAME {
                if frame.last() != Some(&b'\n') {
                    input.skip_until(b'\n')?;
                }
                channel.lock().unwrap().send(error(
                    &Value::Null,
                    -32600,
                    "Frame exceeds 64 KiB",
                ))?;
                continue;
            }
            let mut ch = channel.lock().unwrap();
            match serde_json::from_slice(&frame) {
                Ok(v) => ch.receive(project, v, &mut initialized, &tx)?,
                Err(_) => ch.send(error(&Value::Null, -32700, "Parse error"))?,
            }
        }
        drop(tx);
        worker
            .join()
            .map_err(|_| io::Error::other("Studio scan failed"))?
    })
}

#[cfg(test)]
mod tests;
