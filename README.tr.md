<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>Yes, Chef.</b><br>
  Planı onayla ve uyu. OpenChef, zaten kullandığın Claude Code, Codex ve Antigravity'yi iş bitene kadar tek ekip olarak çalıştırır.
</p>

<p align="center">
  <img src="docs/assets/demo.gif" width="900" alt="OpenChef terminal arayüzünde Chef'e bir istek: Chef bir görev başlatır, bir Claude Code ajanı onu yapar, adım doğrulanıp birleştirilir ve Chef sonucu anlatır">
  <br><sub>Chef'e tek bir istek: bir ajan yapar, OpenChef doğrulayıp birleştirir, Chef anlatır. Claude Haiku ile gerçek bir çalışma, hızlandırılmış.</sub>
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-f2b33d" alt="Lisans: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/durum-geli%C5%9Ftiriliyor-e3b55b" alt="Durum: geliştiriliyor">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
  <a href="#katkıda-bulun"><img src="https://img.shields.io/badge/PR-a%C3%A7%C4%B1k-8fb573" alt="PR'lara açık"></a>
  <a href="https://github.com/ugurboz/openchef/discussions"><img src="https://img.shields.io/badge/tart%C4%B1%C5%9Fmalar-kat%C4%B1l-8fb573" alt="Tartışmalar"></a>
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Türkçe</b> · <a href="https://openchef-agent.vercel.app/tr/">Web sitesi</a>
</p>

> [!WARNING]
> **Henüz yayınlanmadı.** Hedefimiz **v0.1**: kurulum paketi yok, her hafta bir şeyler
> değişiyor ve pürüzler var. Yedeğini aldığın projelerde dene ve neyin bozulduğunu bize
> söyle.

---

OpenChef **yeni bir kodlama aracı değil**; senden **API anahtarı, hesap ya da yeni bir
abonelik istemez**. Zaten kurduğun Claude Code, Codex ve Antigravity'yi kendi hesaplarınla,
tek bir şefin, **Chef**'in yönettiği tek bir mutfak gibi çalıştırır:

- **İş bitene kadar çalışır.** Planı gece onayla; sabah proje yapılmış, test edilmiş ve
  birleştirilmiş olsun. Chef senin yerine geçer: işi düşünür, diğer ajanları yönetir ve
  senin vereceğin onayları verir.
- **Her token yerinde harcanır.** Chef limitlerini senden daha verimli harcar: zor
  adımlara en güçlü model, kolaylara en ucuzu, iş de hakkı en çok kalan aboneliğe.
- **Hiç durmaz.** Bir aboneliğin hakkı bitince diğeri, projeyi baştan okumadan, planla ve
  kısa bir devir notuyla son kontrol edilen adımdan devam eder. Hepsi bitince Chef
  sıfırlanmayı bekler ve kaldığı yerden sürdürür.
- **Yalnızca kontrol edilmiş iş birleşir.** Bir görevin her adımını OpenChef kendisi
  test eder ve birleşmeden önce başka bir sağlayıcının ajanı inceler.

Chef de Claude Code gibi tam bir ajandır: adını verdiğin projeyi bulur, bir şeye bakar,
kodu açıklar ve küçük değişiklikleri senin izin moduna uyarak klasöründe kendisi yapar.
İstersen son değişikliğini geri alır. Daha büyük işleri görev olarak diğer ajanlara verir;
OpenChef bunları kontrol eder, sen de geri alabilirsin. Sen yokken Chef kendisi hiçbir
şeyi değiştirmez.

Ajanların isteklerine, sen bilgisayar başındayken de yokken de, Chef karar verir. İşletim
sistemine uzananlar (sistem klasörleri, gizli ayar dosyaların, `sudo`) sende kalır. Sen
yokken riskli hale gelen görev sandbox'a geçer ve geliştirme orada sürer.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="OpenChef terminal arayüzü: Codex bir adımı uygularken Antigravity inceliyor; Chef Claude Opus'ta; sağda kotalar, görevler ve aşama ağacı">
  <br><sub>Codex bir adımı uygularken Antigravity (Gemini) aynı adımı inceliyor, Chef Claude Opus'ta çalışıyor. Sağda kotalar, görevler ve aşama ağacı. Gerçek bir çalıştırma, taslak değil.</sub>
</p>

## Neden OpenChef

- **Her abonelik sonuna kadar kullanılır.** Claude Pro/Max, ChatGPT Plus/Pro ve Google AI
  Pro'nun her birinin sınırı var. OpenChef işi önemine ve kalan kotaya göre dağıtır,
  sınıra takılınca başka aboneliğe geçer, sıfırlanınca geri döner. Her CLI'ın aynı anda
  kaç oturum açacağına sen karar verirsin; `init` paketine göre önerir.
- **Aşçıların, senin yönteminle.** Adımlar sırayla (günlük işler), yan yana (büyük
  planlar, tek kuyruktan birleşir) ya da birbirini kontrol ederek (önemli işler);
  `ctrl+t` ya da `/mode` ile değiştir ya da Chef'e sadece "dikkatli yap" de.
- **Hiç susmayan bir lider.** Chef kendi CLI'ının kotasının son %20'sini kendine ayırır,
  bu pay azaldıkça önce düşünme seviyesini, sonra modelini ucuzlatır, bittiğinde işi
  başka bir ajana devreder; sana cevap verecek biri hep vardır.
- **Ajanlar birbirini denetler.** Planı bir konsey eleştirir, her adımı başka bir
  sağlayıcı inceler, anlaşmazlıkları üçüncüsü çözer. Tartışmanın derinliği senin
  verdiğin öneme göre ayarlanır; küçük işler ucuz kalır.
- **Karar doğrulamanın, ajanın değil.** Bir adım, komutu geçince (`cargo test`, `pytest`,
  `npm test` …) ve değişikliği commit'lenince biter; ajan "bitti" dediği için değil.
- **Dosyaların senin.** Git projesinde her görev kendi worktree'sinde ve dalında çalışır.
  Başka her klasörde OpenChef her değişikliği gizli bir gölge depoda tutar; `openchef
  undo` her şeyi geri alır.
- **Bırak ve git.** Chef'e gittiğini söyle (ya da `/away`): rutin istekleri Chef karara
  bağlar, riskli hale gelen bir görev sandbox'a geçer ve orada devam eder; döndüğünde
  neler olduğunu anlatan bir rapor bulursun.

## Bugün neler çalışıyor

| Alan | |
|---|---|
| Ajanlar | Claude Code, Codex, Antigravity (agy): canlı oturumlar, devam ettirme, kesme |
| Diğer ajanlar | OpenCode, Cursor CLI ve ACP kayıt defterindeki ajanlar (örneğin Qwen Code) |
| Chef | her zaman açık lider: proje başına sohbetler, işleri kayda geçen onayınla başlatır ve birleştirir, rutin istekleri karşılar, takılan ajanları yönlendirir, kendine kota ayırır ve kotası bitince devreder |
| Akış | Chef'e söylersin; küçük bir isteği tek adımda, büyüğünü planla yürütür (planla → onayla → uygula → incele → birleştir) |
| Modlar | **izole** (adımlar sırayla) ve **ekip** (bağımsız adımlar paralel, bir kuyrukla birleştirilir) |
| Kota | havuz başına pencereler ve sıfırlanma, öneme göre yönlendirme, devretme, sıfırlanmayı bekleme, CLI başına eşzamanlı oturum sınırı |
| İnceleme | plan konseyi, sağlayıcılar arası inceleme ve düzeltme turları, hakemlik, devre kesiciler |
| İzinler | Claude Code'un modları ve kural sözdizimi, varsayılan `acceptEdits`; sadece okuyan komutlar hiç sormaz, "bir daha sorma" proje bazında hatırlanır, rutin istekleri Chef karşılar, gerisi sana gelir |
| Away | `/away` ya da `openchef away on`: risk sınıfları, riskli hale gelen görev sandbox'a geçer, ertelenen istekler (`openchef deferred`), uyanık tutma, `openchef report` |
| Sandbox | `/sandbox`: ajanları ve kontrolleri işletim sistemi sınırlar (macOS'ta Seatbelt, Linux'ta Landlock, Windows'ta AppContainer, tamamlanıyor) |
| Klasörler | sadece git depoları değil, her klasör; `openchef undo` |
| Projeler | nerede çalıştığını hatırlar, bir projeyi her yerden adıyla bulur |
| Arayüzler | Chef'le sohbet, hızlı ayar paneli (`ctrl+s`) ve `/settings` içeren terminal arayüzü (`openchef`); `openchef chat` ve betiklenebilir CLI; hepsi yerel bir daemon'un istemcisi |

**Platformlar:** macOS ve Linux. Windows'ta çalışıyor, CI'da test ediliyor ve terminal
uyumu tamam (konsol karakterleri, yapıştırma, `AltGr`); sandbox'ı hâlâ tamamlanıyor.

**Yapım aşamasında:** Windows sandbox'ı ve ilk sürüm (Homebrew, hazır derlenmiş dosyalar).
Bkz. [yol haritası](#yol-haritası).

## Hızlı başlangıç

**Gerekenler:** `git` ve kurulu, giriş yapılmış en az bir ajan CLI'ı: `claude`, `codex`,
`agy`, `opencode`, `cursor-agent` ya da ACP konuşan başka bir ajan.

```sh
brew install ugurboz/tap/openchef
```

Kabuk yükleyicisi, PowerShell ve elle indirme: [kurulum rehberi](https://openchef-agent.vercel.app/tr/start/install/).
Kaynaktan (Rust gerekir): `cargo install --git https://github.com/ugurboz/openchef openchef --locked`.

```sh
openchef init      # CLI'larını bulur, CLI başına oturum sayısını ve Chef'in payını sorar, ~/.openchef/config.toml yazar
openchef doctor    # CLI'ları, girişleri, yapılandırmayı ve sandbox'ı kontrol eder
openchef           # terminal arayüzünü açar
```

TUI'de Chef'e ne istediğini söyleyip Enter'a bas. Chef küçük bir isteği hemen yürütür,
büyüğünü planlar ve hiçbir şey değişmeden önce planı sana gösterir. `/help` bütün
komutları listeler; `ctrl+s` hızlı ayarları açar (away, sandbox, Chef'in modeli, mod,
önem), `/away` gittiğini söyler, `shift+tab` izin modunu değiştirir, `ctrl+t` izole/ekip
arasında geçer, `/chef` Chef'in ne yaptığını gösterir.

Kabuktan:

```sh
openchef status                     # görevler ve adımları
openchef merge <görev>              # biten bir görevi kendi dalına al
openchef away on                    # gidiyorsun: rutin istekler geçer, yeni görevler sandbox'ta
openchef deferred                   # sen yokken seni bekleyenler
openchef report <görev>             # bir görevin yaptıkları
openchef projects myapp             # bir projeyi adıyla bul
```

İstekten birleşmiş sonuca ilk görev, adım adım: [kullanıcı kılavuzu](docs/user-guide.md#a-first-task-from-request-to-merged-result) (İngilizce).

<p align="center">
  <img src="docs/assets/tui-done.png" width="900" alt="TUI'de biten bir pipeline: uygulama, doğrulama, sağlayıcılar arası inceleme ve tamamlanmış aşama ağacı">
  <br><sub>Biten bir pipeline: Codex'in değişikliği, geçen doğrulama ve Gemini'nin incelemesi, hepsi görevin olaylarında.</sub>
</p>

## Nasıl çalışır

```mermaid
flowchart LR
    you([Sen]) <-->|sohbet| chef{{Chef}}
    chef --> plan[Plan + konsey]
    plan -->|onayın| impl[Worktree'de uygula]
    impl --> verify{Doğrula}
    verify -->|geçmedi| impl
    verify -->|geçti| review[Başka sağlayıcıdan inceleme]
    review -->|bulgular| impl
    review -->|temiz| merge[Birleştir]
    merge -->|rapor| chef
```

Küçük bir daemon durumu (SQLite), ajan oturumlarını ve kota resmini tutar; TUI ve CLI onunla
yerel bir soket üzerinden konuşur. Git projesinde ajanlar çalışma ağacına hiç dokunmaz: her
görevin kendi worktree'si ve dalı olur, sonuç bir birleştirmeyle eve gelir. Her kararın
yazılı gerekçesi [`docs/decisions/log.md`](docs/decisions/log.md) içinde.

## Yol haritası

**v0.1 (sürüyor)**
- [x] Ajanlar, pipeline, kota yönlendirme ve devretme, sağlayıcılar arası inceleme
- [x] Terminal arayüzü, izinler, gözetimsiz mod, rapor
- [x] macOS ve Linux sandbox'ı, her klasörde görev, proje hafızası
- [x] Ofisin çekirdeği: Chef'le sohbetler, Chef'in araçları ve kayda geçen onay, Chef hiç kapanmaz, CLI başına oturum sınırı
- [x] Windows terminal uyumu
- [x] Ofis TUI'de: Chef'le sohbet, `/settings`, hızlı panel, `openchef chat`
- [x] Away: tek anahtar, Chef senin yerine geçer, riskli görev sandbox'a geçer
- [x] Gece boyu uçtan uca çalıştırma (sandbox varsayılanları)
- [x] İngilizce, Türkçe, Çince ve İspanyolca [web sitesi](https://openchef-agent.vercel.app/tr/)
- [ ] Windows sandbox'ı
- [ ] Yayın: Homebrew, hazır derlenmiş dosyalar

**v0.2**
- [ ] **Docker desteği:** Docker kuruluysa sandbox'lı görevler, uzun gözetimsiz
  çalışmalarda daha güçlü yalıtım için otomatik olarak bir konteynerde çalışır. Docker
  yoksa hiçbir şey değişmez: OpenChef Docker'ı asla zorunlu kılmaz.
- [ ] Windows için winget ve Scoop paketleri

**Daha sonra**
- Görev başına yerleşik hafif sanal makine (Virtualization.framework, KVM, Windows hypervisor)
- Ağ izin listeleri ve gerçek kimlik bilgilerini sınırlı ortamın dışında tutmak
- Masaüstü / menü çubuğu uygulaması

Ayrıntılar ve görev kartları: [`docs/plan/roadmap.md`](docs/plan/roadmap.md).

## Katkıda bulun

OpenChef açık geliştiriliyor ve **yardımına çok seviniriz**; Rust bilsen de bilmesen de.

- **Dene ve neyin bozulduğunu söyle.** Ne çalıştırdığını, ne beklediğini ve ne olduğunu
  yazarak [bir issue aç](https://github.com/ugurboz/openchef/issues/new).
- **Bir iş seç.** [`good first issue`](https://github.com/ugurboz/openchef/labels/good%20first%20issue)
  ve [`help wanted`](https://github.com/ugurboz/openchef/labels/help%20wanted) etiketli
  issue'lar iyi bir başlangıç. Kimse aynı işi iki kez yapmasın diye üstlendiğini issue'da
  yaz.
- **Pull request gönder.** Her PR'da tek değişiklik, `main` üzerinden. Push etmeden önce
  [`AGENTS.md`](AGENTS.md) içindeki yerel kontrolleri çalıştır (fmt, clippy, testler,
  dokümanlar, `cargo deny`). Aynı dosya bu depoda çalışan yapay zekâ ajanlarının
  kurallarını da içerir; bir ajanla kodluyorsan onu oraya yönlendir.
- **Fikirler ve büyük değişiklikler:** zaman harcamadan önce şekli üzerinde anlaşmak için
  önce bir issue aç.

## Destek

- **Sorular, fikirler ve yaptıklarını göstermek:** [GitHub Discussions](https://github.com/ugurboz/openchef/discussions)
  ([buradan başla](https://github.com/ugurboz/openchef/discussions/336)); Türkçe yazabilirsin.
- **Hatalar:** [GitHub Issues](https://github.com/ugurboz/openchef/issues).
- **Güvenlik sorunu ya da herkese açık yazmak istemediğin bir şey:**
  **iletisim.ugurboz@gmail.com** adresine yaz.

## Güvenlik notları

- OpenChef ajan CLI'larını senin bilgisayarında, senin girişlerinle çalıştırır.
  Sandbox modu dışında senin yapabildiğin her şeyi yapabilirler; neyi sormadan
  yapabileceklerine izin modu ve senin kuralların karar verir.
- Sandbox modu dosyaları sınırlar, ağı değil: bir ajan yine de dışarı veri gönderebilir.
  v0.2'deki Docker desteği ve sonraki ağ izin listeleri bunu çözecek.
- Kota yoklamaları, ne kadar hakkın kaldığını göstermek için CLI'ların kayıtlı girişlerini
  okur ve belgelenmemiş kullanım uç noktalarını çağırır. Varsayılan olarak açıktır,
  `openchef quota probes off` ile kapatılabilir.
- OpenChef'in neyi koruduğu ve neyi korumadığı (gece çalıştırmadan önce oku, İngilizce):
  [`docs/security.md`](docs/security.md).

### Normal mod ve sandbox modu

Yeni görevler varsayılan olarak **normal modda** çalışır: ajanlar, izin modu ve senin
kuralların içinde, bilgisayarında senin çalışacağın gibi çalışır. **Sandbox modunda**
ajanlar ve her doğrulama komutu OpenChef'in işletim sistemi sandbox'ında çalışır: yalnızca
görevin worktree'sine yazabilir, özel dosyalarını okuyamazlar; Chef de isteklerine bu
sınırlar içinde karar verir. TUI'de `/sandbox` ile geçiş yaparsın: farkı anlatır ve bir
şey değiştirmeden önce sorar; yalnızca yeni görevlere uygulanır. Sen yokken yeni görevler,
aksini söylemedikçe sandbox'ta başlar. Bu makinenin sandbox'ı destekleyip
desteklemediğini `openchef doctor` söyler.

## Dokümantasyon

- Web sitesi ve belgeler: [openchef-agent.vercel.app/tr/](https://openchef-agent.vercel.app/tr/)
- Kullanım kılavuzu (İngilizce): [`docs/user-guide.md`](docs/user-guide.md)
- Mimari: [`docs/architecture.md`](docs/architecture.md)
- Kararlar ve gerekçeleri: [`docs/decisions/log.md`](docs/decisions/log.md)
- Yol haritası ve görev kartları: [`docs/plan/`](docs/plan/roadmap.md)
- Katkı (insanlar ve ajanlar için): [`AGENTS.md`](AGENTS.md), [`docs/plan/team.md`](docs/plan/team.md)

## Ekip

| | | |
|---|---|---|
| **Uğur Boz** | [@ugurboz](https://github.com/ugurboz) | Lider ve bakımcı: mimari, motor, Chef ve ofis |
| **İbrahim Taşkıran** | [@Ibrahim-Taskiran](https://github.com/Ibrahim-Taskiran) | Windows: süreçler, sandbox, terminal uyumu |
| **Elif Zehra Ünal** | [@elifzehraunal](https://github.com/elifzehraunal) | Terminal arayüzü ve dokümantasyon |

OpenChef, daha önceki bir Go sürümünün Rust ile yeniden yazımıdır; o sürüm davranış
referansı olarak [`ugurboz/openchef-go`](https://github.com/ugurboz/openchef-go) deposunda
(`go-reference` etiketi) duruyor.

## Lisans

[Apache Lisansı 2.0](LICENSE). Bkz. [`NOTICE`](NOTICE).

OpenChef bağımsız bir projedir; Anthropic, OpenAI ya da Google ile bağlantılı değildir ve
onlar tarafından desteklenmez. Claude Code, Codex ve Antigravity sahiplerinin ürünleridir
ve senin hesaplarınla, resmi CLI'ları üzerinden kullanılır.
