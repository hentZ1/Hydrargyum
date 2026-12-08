#!/usr/bin/env bash
# Script para baixar binários do coturn para vendoring
# Usado pelo workflow de release do GitHub Actions

set -euo pipefail

PLATFORM="${1:-}"
ARCH="${2:-}"
OUTPUT_DIR="${3:-./crates/desktop/resources/coturn}"

if [ -z "$PLATFORM" ] || [ -z "$ARCH" ]; then
    echo "Uso: $0 <plataforma> <arquitetura> <diretorio_saida>"
    echo "Exemplo: $0 linux x64 ./crates/desktop/resources/coturn/linux-x64"
    exit 1
fi

mkdir -p "$OUTPUT_DIR"

# Versão do coturn
COTURN_VERSION="4.5.1.7"

case "$PLATFORM" in
    linux)
        case "$ARCH" in
            x64)
                BIN_NAME="coturn-linux-x64"
                URL="https://github.com/coturn/coturn/releases/download/${COTURN_VERSION}/coturn-${COTURN_VERSION}-linux-x86_64.tar.gz"
                ;;
            arm64)
                BIN_NAME="coturn-linux-arm64"
                URL="https://github.com/coturn/coturn/releases/download/${COTURN_VERSION}/coturn-${COTURN_VERSION}-linux-aarch64.tar.gz"
                ;;
            *)
                echo "Arquitetura não suportada para Linux: $ARCH"
                exit 1
                ;;
        esac
        ;;
    win)
        case "$ARCH" in
            x64)
                BIN_NAME="coturn.exe"
                URL="https://github.com/coturn/coturn/releases/download/${COTURN_VERSION}/coturn-${COTURN_VERSION}-windows-x86_64.zip"
                ;;
            *)
                echo "Arquitetura não suportada para Windows: $ARCH"
                exit 1
                ;;
        esac
        ;;
    mac)
        case "$ARCH" in
            arm64)
                BIN_NAME="coturn"
                URL="https://github.com/coturn/coturn/releases/download/${COTURN_VERSION}/coturn-${COTURN_VERSION}-macos-arm64.tar.gz"
                ;;
            x64)
                BIN_NAME="coturn"
                URL="https://github.com/coturn/coturn/releases/download/${COTURN_VERSION}/coturn-${COTURN_VERSION}-macos-x86_64.tar.gz"
                ;;
            *)
                echo "Arquitetura não suportada para macOS: $ARCH"
                exit 1
                ;;
        esac
        ;;
    *)
        echo "Plataforma não suportada: $PLATFORM"
        exit 1
        ;;
esac

echo "Baixando coturn para ${PLATFORM}-${ARCH}..."
echo "URL: $URL"

# Baixar e extrair
TMP_DIR=$(mktemp -d)
curl -fsSL "$URL" -o "$TMP_DIR/coturn.tar.gz"

# Extrair (suporte a tar.gz e zip)
if [[ "$URL" == *.zip ]]; then
    unzip -o "$TMP_DIR/coturn.tar.gz" -d "$TMP_DIR"
else
    tar -xzf "$TMP_DIR/coturn.tar.gz" -C "$TMP_DIR"
fi

# Encontrar o binário do coturn extraído
FOUND_BINARY=$(find "$TMP_DIR" -name "turnserver" -o -name "coturn" -o -name "coturn.exe" 2>/dev/null | head -1)

if [ -z "$FOUND_BINARY" ]; then
    echo "ERRO: Não foi encontrado binário do coturn no pacote baixado"
    rm -rf "$TMP_DIR"
    exit 1
fi

# Copiar para o diretório de saída
OUTPUT_PATH="$OUTPUT_DIR/$BIN_NAME"
cp "$FOUND_BINARY" "$OUTPUT_PATH"
chmod +x "$OUTPUT_PATH"

echo "Binário copiado para: $OUTPUT_PATH"

# Limpeza
rm -rf "$TMP_DIR"

echo "Download concluído com sucesso!"
