use rig_plugins::scan_vst3_path;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--vst3-path" {
        let plugins = scan_vst3_path(Path::new(&args[2]));
        print_json_or_exit(&plugins);
        return;
    }

    #[cfg(target_os = "linux")]
    let plugins = scan_linux_isolated();

    #[cfg(not(target_os = "linux"))]
    let plugins = rig_plugins::scan_in_process();

    print_json_or_exit(&plugins);
}

fn print_json_or_exit(plugins: &[rig_core::PluginDescriptor]) {
    match serde_json::to_string(plugins) {
        Ok(json) => println!("{}", json),
        Err(e) => {
            eprintln!("Failed to serialize plugin catalog: {}", e);
            std::process::exit(1);
        }
    }
}

/// On Linux, scan each `.vst3` bundle in its own short-lived child process with a per-plugin
/// timeout so a hanging Wine/yabridge or headless-GUI plugin never blocks native VST3 discovery.
#[cfg(target_os = "linux")]
fn scan_linux_isolated() -> Vec<rig_core::PluginDescriptor> {
    use std::collections::HashSet;
    use std::io::Read;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Ok(exe) = std::env::current_exe() else {
        return rig_plugins::scan_in_process();
    };

    let mut roots: Vec<PathBuf> = Vec::new();
    roots.push(rig_core::Storage::default_root().join("plugins").join("vst3"));
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(home).join(".vst3"));
    }
    roots.push(PathBuf::from("/usr/lib/vst3"));
    roots.push(PathBuf::from("/usr/local/lib/vst3"));
    roots.push(PathBuf::from("/usr/lib/x86_64-linux-gnu/vst3"));
    roots.push(PathBuf::from("/usr/lib/aarch64-linux-gnu/vst3"));

    let mut bundles: Vec<PathBuf> = Vec::new();
    for root in roots {
        collect_vst3_bundles(&root, &mut bundles);
    }
    bundles.sort();
    bundles.dedup();

    let timeout = Duration::from_secs(6);
    let mut seen_uids: HashSet<String> = HashSet::new();
    let mut out: Vec<rig_core::PluginDescriptor> = Vec::new();

    for bundle in bundles {
        let mut child = match Command::new(&exe)
            .arg("--vst3-path")
            .arg(&bundle)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rig-scan: failed to spawn child for {}: {}", bundle.display(), e);
                continue;
            }
        };

        let start = Instant::now();
        let finished = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        eprintln!(
                            "rig-scan: timed out after {}s scanning {} (skipping)",
                            timeout.as_secs(),
                            bundle.display()
                        );
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break None,
            }
        };

        let Some(status) = finished else {
            continue;
        };
        if !status.success() {
            continue;
        }

        let mut stdout = String::new();
        if let Some(mut pipe) = child.stdout.take() {
            let _ = pipe.read_to_string(&mut stdout);
        }
        let json_line = stdout
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('['))
            .unwrap_or(stdout.trim());
        if let Ok(found) = serde_json::from_str::<Vec<rig_core::PluginDescriptor>>(json_line) {
            for desc in found {
                if seen_uids.insert(desc.uid.clone()) {
                    out.push(desc);
                }
            }
        }
    }

    for desc in rig_plugins::scan_lv2_plugins() {
        if seen_uids.insert(desc.uid.clone()) {
            out.push(desc);
        }
    }

    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.format.label().cmp(b.format.label()))
    });
    out
}

#[cfg(target_os = "linux")]
fn collect_vst3_bundles(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_vst3 = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("vst3"))
            .unwrap_or(false);
        if is_vst3 {
            out.push(path);
        } else if path.is_dir() {
            collect_vst3_bundles(&path, out);
        }
    }
}
