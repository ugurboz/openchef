---
title: Kurulum
description: openchef'i Homebrew, bir kabuk betiği ya da PowerShell ile kurun.
---

OpenChef; macOS, Linux ve Windows için tek ve kendi başına yeten bir dosyadır. Docker,
Node ya da Python gerekmez. Tek ön koşul, yönettiği ajan araçlarının kurulu olması ve
her zamanki gibi giriş yapılmış olmasıdır:

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`)
- [Codex CLI](https://github.com/openai/codex) (`codex`)
- Antigravity (`agy`)
- OpenCode (`opencode`)
- Cursor CLI (`cursor-agent`)
- `openchef init` komutunun bulduğu, ACP konuşan diğer ajanlar (örneğin Qwen Code)

Başlamak için biri yeter; yalnızca Cursor CLI yetmez: izinlerine kendi karar verdiği için
OpenChef onu yalnızca korumalı alanda (sandbox) çalıştırır, hiçbir zaman Chef yapmaz. İki ya da daha fazla sağlayıcıyla OpenChef daha yararlı olur,
çünkü incelemeler ve devir *başka* bir sağlayıcıya gider.

## Homebrew (macOS ve Linux)

```sh
brew install ugurboz/tap/openchef
```

Güncellemek için: `brew upgrade openchef`.

## Kabuk betiği (macOS ve Linux)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.sh | sh
```

Betik, platformunuza uygun arşivi GitHub sürümünden indirir, SHA-256 özetini doğrular ve
`openchef`'i `~/.cargo/bin` içine kurar. glibc sürümü standart derleme için eski kalan
Linux sistemlerde onun yerine statik (musl) derlemeyi kurar. Güncellemek için yeniden
çalıştırın.

## PowerShell (Windows)

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.ps1 | iex"
```

Güncellemek için aynı komutu yeniden çalıştırın, ama önce arka plandaki daemon'u durdurun:
Windows çalışan bir programı değiştirmez ve betik hata vererek biter.

```powershell
openchef daemon stop
```

## Elle indirme

Her [GitHub sürümünde](https://github.com/ugurboz/openchef/releases) platform başına bir
arşiv, her birinin yanında bir `.sha256` dosyası ve bir CycloneDX SBOM bulunur.

| Platform | Arşiv |
|---|---|
| macOS, Apple silicon | `openchef-aarch64-apple-darwin.tar.xz` |
| macOS, Intel | `openchef-x86_64-apple-darwin.tar.xz` |
| Linux, x86-64 | `openchef-x86_64-unknown-linux-gnu.tar.xz` (ya da statik `-musl`) |
| Linux, ARM64 | `openchef-aarch64-unknown-linux-gnu.tar.xz` |
| Windows, x86-64 | `openchef-x86_64-pc-windows-msvc.zip` |

## İndirmeyi doğrulama

Sürüm arşivleri, sürüm iş akışının Sigstore ile imzaladığı
[derleme kaynağı kanıtını](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations)
taşır. GitHub CLI ile:

```sh
gh attestation verify openchef-aarch64-apple-darwin.tar.xz --repo ugurboz/openchef
```

Dosyalar bağımlılık ağaçlarını da içinde taşır; `cargo audit bin $(which openchef)` onları
RustSec güvenlik veritabanına karşı denetler.

## Kurulumu kontrol etme

```sh
openchef version
openchef doctor
```

`doctor`, bulduğu ajan araçlarını, sürümlerini ve giriş durumlarını, yapılandırmanın
geçerli olup olmadığını listeler. [Hızlı başlangıç](../quickstart/) ile devam edin.

## Kaldırma

Dosyayı silin (`brew uninstall openchef` ya da `~/.cargo/bin/openchef`'i silin). Bütün
görevleri ve ayarları unutmak istiyorsanız `~/.openchef` klasörünü de silin. Görev dalları
(`openchef/<görev>`) siz silene kadar depolarınızda kalır.
