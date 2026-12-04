use rig_plugins::scan_in_process;

fn main() {
    let plugins = scan_in_process();
    match serde_json::to_string(&plugins) {
        Ok(json) => println!("{}", json),
        Err(e) => {
            eprintln!("Failed to serialize plugin catalog: {}", e);
            std::process::exit(1);
        }
    }
}
