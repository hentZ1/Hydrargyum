use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    // Copiar binário do coturn vendored para o diretório de saída do executável
    // para que ele esteja sempre ao lado do binário em modo de desenvolvimento.
    copy_coturn_binary();
}

fn copy_coturn_binary() {
    let platform = match std::env::consts::OS {
        "linux" => "linux",
        "windows" => "win",
        "macos" => "mac",
        _ => {
            println!("cargo:warning=Plataforma não suportada para coturn vendored: {}", std::env::consts::OS);
            return;
        }
    };

    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => std::env::consts::ARCH,
    };

    let exe_name = if cfg!(target_os = "windows") {
        "coturn.exe"
    } else {
        "coturn"
    };

    // Diretório de origem: resources/coturn/<platform>-<arch>/<exe_name>
    let source_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("resources")
        .join("coturn")
        .join(format!("{platform}-{arch}"));

    let source_file = source_dir.join(&exe_name);

    if !source_file.exists() {
        println!(
            "cargo:warning=Binário coturn vendored não encontrado em: {}. \
             O TURN não estará disponível em modo de desenvolvimento.",
            source_file.display()
        );
        return;
    }

    // Diretório de destino: target/<profile>/resources/coturn/<platform>-<arch>/<exe_name>
    // Isso garante que o binário esteja ao lado do executável em modo de desenvolvimento.
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let target_dir = PathBuf::from(
        env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".to_string())
    )
    .join(profile)
    .join("resources")
    .join("coturn")
    .join(format!("{platform}-{arch}"));

    let dest_file = target_dir.join(&exe_name);

    // Criar diretório de destino se necessário
    if let Some(parent) = dest_file.parent() {
        let _ = fs::create_dir_all(parent);
    }

    // Copiar o binário
    match fs::copy(&source_file, &dest_file) {
        Ok(_) => {
            println!(
                "cargo:info=Coturn vendored copiado: {} -> {}",
                source_file.display(),
                dest_file.display()
            );
            // Tornar executável no Linux/macOS
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dest_file, fs::Permissions::from_mode(0o755));
            }
        }
        Err(e) => {
            println!(
                "cargo:warning=Falha ao copiar binário coturn: {}",
                e
            );
        }
    }
}
