//! Offline, read-only harness. Print no file names, identity values or QR data.
use lr_kyc_engine::{Engine, Error, Identity};
use std::{env, fs, path::PathBuf, process::ExitCode};

#[path = "inspect/camera.rs"]
mod camera;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    let related = args.peek().is_some_and(|s| s == "--same-holder");
    let negative = args.peek().is_some_and(|s| s == "--expect-rejection");
    let camera = args.peek().is_some_and(|s| s == "--camera-check");
    if related || negative || camera {
        args.next();
    }
    let paths: Vec<_> = args.map(PathBuf::from).collect();
    if paths.is_empty() || (related && paths.len() < 2) {
        eprintln!("Usage: inspect [--same-holder | --expect-rejection | --camera-check] IMAGE ...");
        return ExitCode::FAILURE;
    }
    let Some(root) = env::var_os("KYC_MODEL_DIR") else {
        eprintln!("Set KYC_MODEL_DIR");
        return ExitCode::FAILURE;
    };
    let Ok(mut engine) = Engine::load(&PathBuf::from(root)) else {
        eprintln!("Check model files and checksums");
        return ExitCode::FAILURE;
    };
    if let Some(key) = env::var_os("KYC_EPHILID_PUBLIC_KEY")
        && !key
            .to_str()
            .is_some_and(|value| engine.set_ephil_key(value).is_ok())
    {
        eprintln!("Invalid KYC_EPHILID_PUBLIC_KEY");
        return ExitCode::FAILURE;
    }
    let mut success = true;
    let mut first: Option<Identity> = None;
    let today = chrono::Utc::now().date_naive();
    for (i, path) in paths.into_iter().enumerate() {
        print!("{}  ", i + 1);
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 8 << 20) {
            println!("missing, oversized or invalid input");
            success = false;
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            println!("read error");
            success = false;
            continue;
        };
        match engine.scan_with_source(&bytes, today) {
            Ok((id, paper, turns)) => {
                println!(
                    "extracted  {}",
                    if paper { "paper ePhilID" } else { &id.id_type }
                );
                if negative {
                    success = false;
                }
                if camera {
                    success &= camera::check(&mut engine, &bytes, (id, paper, turns), today);
                } else if related {
                    if let Some(prev) = &first {
                        let common = prev.last_name == id.last_name
                            && prev.first_name == id.first_name
                            && prev.dob == id.dob;
                        let same_type = prev.id_type != id.id_type
                            || (prev.id_number == id.id_number
                                && prev.middle_name == id.middle_name
                                && prev.expiry == id.expiry);
                        println!("   shared fields agree: {}", common && same_type);
                        success &= common && same_type;
                    } else {
                        first = Some(id);
                    }
                }
            }
            Err(Error::Rejected(issue)) => {
                println!(
                    "rejected  {}  {:?}  {:?}",
                    issue.id_type.unwrap_or("unknown"),
                    issue.code,
                    issue.fields_read
                );
                success &= !related && !camera;
            }
            Err(error) => {
                println!("error  {error:?}");
                success = false;
            }
        }
    }
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
