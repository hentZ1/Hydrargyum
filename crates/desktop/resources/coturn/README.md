# Binários do Coturn (Vendored)

Este diretório contém os binários do coturn empacotados com a aplicação.

## Estrutura esperada

```
resources/coturn/
├── linux-x64/
│   └── coturn          # Linux x86_64
├── linux-arm64/
│   └── coturn          # Linux ARM64
├── win-x64/
│   └── coturn.exe      # Windows x86_64
└── mac-arm64/
    └── coturn          # macOS ARM64 (Apple Silicon)
```

## Como obter os binários

Os binários são baixados automaticamente durante o workflow de release do GitHub Actions via o script `scripts/download-coturn.sh`.

Para build local, você pode:

1. Instalar o coturn no sistema (`sudo apt install coturn`) - usado como fallback
2. Ou colocar os binários compilados manualmente neste diretório

## Plataformas suportadas

- Linux x86_64
- Linux ARM64
- Windows x86_64
- macOS ARM64 (Apple Silicon)
- macOS x86_64 (Intel)
