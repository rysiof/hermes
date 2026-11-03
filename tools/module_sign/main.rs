//! Signs loadable modules, for a kernel with CONFIG_MODULE_SIG to check, by `hermes_crypto::module_sig`:
//! the same code that checks them, so the two can't disagree about the format.
//!
//!     module_sign sign <key> <module> <signed module>
//!     module_sign public-key <key>            # the hex for CONFIG_MODULE_SIG_KEY
//!     module_sign verify <public key hex> <signed module>
//!
//! A key is a file of 64 hex digits: an Ed25519 seed. It's a secret, unlike the development key here.

use hermes_crypto::ed25519::SigningKey;
use hermes_crypto::module_sig;
use std::process::ExitCode;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn seed(path: &str) -> Result<[u8; 32], String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != 64 {
        return Err(format!("{path}: a key is 64 hex digits"));
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(out)
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [command, key, input, output] if command == "sign" => {
            let key = SigningKey::from_seed(&seed(key)?);
            let image = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
            if module_sig::split(&image).is_ok() {
                return Err(format!("{input} is signed already"));
            }
            let signed = [image.as_slice(), &module_sig::trailer(&image, &key)].concat();
            std::fs::write(output, signed).map_err(|e| format!("{output}: {e}"))
        }
        [command, key] if command == "public-key" => {
            println!("{}", hex(&SigningKey::from_seed(&seed(key)?).public_key()));
            Ok(())
        }
        [command, public, input] if command == "verify" => {
            if public.len() != 64 || !public.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("a public key is 64 hex digits".into());
            }
            let key = module_sig::public_key_from_hex(public);
            let signed = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
            module_sig::verify(&signed, &key).map_err(|e| format!("{input}: {e:?}"))?;
            Ok(())
        }
        _ => Err("usage: module_sign sign <key> <module> <signed> | public-key <key> | verify <hex> <signed>".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("module_sign: {message}");
            ExitCode::FAILURE
        }
    }
}
