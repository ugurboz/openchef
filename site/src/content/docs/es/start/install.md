---
title: Instalar
description: Instala el binario de openchef con Homebrew, un script de shell o PowerShell.
---

:::note[Aún no publicado]
La primera versión de OpenChef (v0.1) viene en camino. Mientras llega no hay paquetes: compílalo
desde el código fuente con `cargo install --git https://github.com/ugurboz/openchef --locked openchef`
(necesitas [Rust](https://rustup.rs) y `git`). Los comandos siguientes funcionarán a partir de ese lanzamiento.
:::

OpenChef es un único binario autónomo para macOS, Linux y Windows. No requiere Docker,
Node ni Python. Los únicos requisitos previos son los CLI de los agentes que dirige, instalados
y con sesión iniciada tal como los usas normalmente:

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`)
- [Codex CLI](https://github.com/openai/codex) (`codex`)
- Antigravity (`agy`)
- OpenCode (`opencode`)
- Cursor CLI (`cursor-agent`)
- otros agentes que hablan ACP, como Qwen Code, que encuentra `openchef init`

Con uno de ellos basta para empezar; OpenChef se vuelve más útil con dos o más proveedores,
porque las revisiones y el relevo por agotamiento pasan a un proveedor *distinto*.

## Homebrew (macOS y Linux)

```sh
brew install ugurboz/tap/openchef
```

Actualiza con `brew upgrade openchef`.

## Script de shell (macOS y Linux)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.sh | sh
```

El script descarga el archivo comprimido de tu plataforma desde el lanzamiento en GitHub,
comprueba su suma de verificación SHA-256 e instala `openchef` en `~/.cargo/bin`. En sistemas
Linux cuya glibc sea demasiado antigua para la compilación estándar, instala en su lugar la
compilación estática (musl). Vuelve a ejecutarlo para actualizar.

## PowerShell (Windows)

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.ps1 | iex"
```

## Descarga manual

Cada [lanzamiento en GitHub](https://github.com/ugurboz/openchef/releases) incluye un archivo
por plataforma, un `.sha256` junto a cada uno y un SBOM en formato CycloneDX.

| Plataforma | Archivo |
|---|---|
| macOS, Apple silicon | `openchef-aarch64-apple-darwin.tar.xz` |
| macOS, Intel | `openchef-x86_64-apple-darwin.tar.xz` |
| Linux, x86-64 | `openchef-x86_64-unknown-linux-gnu.tar.xz` (o `-musl`, estático) |
| Linux, ARM64 | `openchef-aarch64-unknown-linux-gnu.tar.xz` |
| Windows, x86-64 | `openchef-x86_64-pc-windows-msvc.zip` |

## Verificar una descarga

Los archivos de lanzamiento llevan [procedencia de compilación](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations)
firmada con Sigstore por el flujo de publicación. Con el CLI de GitHub:

```sh
gh attestation verify openchef-aarch64-apple-darwin.tar.xz --repo ugurboz/openchef
```

Los binarios también integran su árbol de dependencias, así que `cargo audit bin $(which openchef)`
los comprueba frente a la base de datos de avisos de seguridad RustSec.

## Comprobar la instalación

```sh
openchef version
openchef doctor
```

`doctor` muestra los CLI de agentes encontrados, sus versiones y estado de sesión, y si la
configuración es válida. Continúa con la [guía de inicio rápido](../quickstart/).

## Desinstalar

Elimina el binario (`brew uninstall openchef` o borra `~/.cargo/bin/openchef`) y, si quieres
olvidar todas las tareas y ajustes, el directorio `~/.openchef`. Las ramas de tareas
(`openchef/<task>`) permanecen en tus repositorios hasta que las borres.
