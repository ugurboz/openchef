<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>Yes, Chef.</b><br>
  Claude Code'un limiti dolunca Codex devam eder. OpenChef, zaten ödediğin kodlama ajanlarını tek bir şefin yönettiği tek ekip olarak çalıştırır.
</p>

<p align="center">
  <img src="docs/assets/demo.gif" width="900" alt="OpenChef terminal arayüzünde Chef'e bir istek: Chef bir görev başlatır, bir Claude Code ajanı onu yapar, adım doğrulanıp birleştirilir ve Chef sonucu anlatır">
  <br><sub>Chef'e tek bir istek: bir ajan yapar, OpenChef doğrulayıp birleştirir, Chef anlatır. Claude Haiku ile gerçek bir çalışma, hızlandırılmış.</sub>
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-f2b33d" alt="Lisans: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/durum-beta-e3b55b" alt="Durum: beta">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
  <a href="#katkıda-bulun"><img src="https://img.shields.io/badge/PR-a%C3%A7%C4%B1k-8fb573" alt="PR'lara açık"></a>
  <a href="https://github.com/ugurboz/openchef/discussions"><img src="https://img.shields.io/badge/tart%C4%B1%C5%9Fmalar-kat%C4%B1l-8fb573" alt="Tartışmalar"></a>
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Türkçe</b> · <a href="https://openchef-agent.vercel.app/tr/">Web sitesi</a>
</p>

Claude Code, Codex ya da Antigravity zaten sende var. Her birinin kendi limiti var ve
limiti dolan duruyor. OpenChef hepsini tek terminalde toplar. Sen tek bir lider ajanla,
**Chef**'le konuşursun; Chef işi planlar, her adımı uygun olan ve hakkı kalan ajana verir,
sonucu kontrol eder ve birleştirir.

- **Limit dolunca durmaz.** Bir aboneliğin hakkı bitince sıradaki ajan son biten adımdan
  devam eder. Hepsi bitince Chef sıfırlanmayı bekler.
- **Hiçbir ajan kendi işine not vermez.** Testlerini OpenChef kendisi çalıştırır, küçük
  işler dışındakileri başka bir sağlayıcının ajanı inceler. Bir değişikliği hiçbir şey
  kontrol etmediyse Chef bunu söyler.
- **Başından kalkabilirsin.** Gittiğini söyle: rutin istekleri Chef karşılar, riskli iş
  sandbox'a geçer, sana kalanlar bir raporla dönüşünü bekler.
- **Projen senin kalır.** Görevler kendi git çalışma ağacında çalışır. Küçük değişiklikleri
  Chef klasöründe kendisi yapar, komut çalıştırmadan önce sorar ve son değişikliğini geri
  alabilir.

API anahtarı, hesap ya da yeni bir abonelik istemez, telemetri göndermez ve hesap
girişlerine hiç dokunmaz: kurduğun resmî CLI'ları çalıştırır.

> [!NOTE]
> **Bu bir beta.** Git'te tuttuğun projelerde dene ve
> [neyin bozulduğunu bize söyle](https://github.com/ugurboz/openchef/issues/new).

## Kurulum

**Gerekenler:** `git` ve şunlardan en az biri, kurulu ve girişi yapılmış: `claude`, `codex`,
`agy`, `opencode`, `cursor-agent` ya da ACP konuşan başka bir ajan (Qwen Code gibi).

```sh
brew install ugurboz/tap/openchef
```

Diğer yollar (kabuk kurucusu, Windows, kaynaktan):
[kurulum rehberi](https://openchef-agent.vercel.app/tr/start/install/).

```sh
openchef init      # CLI'larını bulur ve ~/.openchef/config.toml dosyasını yazar
openchef doctor    # CLI'ları, girişleri ve sandbox'ı kontrol eder
openchef           # terminal arayüzünü açar
```

Bir projeye gir, `openchef` yaz ve ne istediğini söyle: *"--verbose seçeneği ekle, testiyle
birlikte"*. Küçük iş hemen başlar; büyüğünde Chef önce planı gösterir. `/help` komutları
listeler. İlk görevi adım adım anlatan [kullanım kılavuzu](docs/user-guide.md) İngilizcedir.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="OpenChef terminal arayüzü: Codex bir adımı uygularken Antigravity inceliyor; Chef Claude Opus'ta; sağda kotalar, görevler ve aşama ağacı">
  <br><sub>Codex bir adımı uygularken Antigravity (Gemini) inceliyor; Chef, Claude Opus'ta. Gerçek bir çalışma.</sub>
</p>

## Nasıl çalışır

```mermaid
flowchart LR
    sen([Sen]) <-->|sohbet| chef{{Chef}}
    chef --> plan[Plan]
    plan -->|onayın| yap[Bir ajan kendi çalışma ağacında yapar]
    yap --> test{Testlerin}
    test -->|kaldı| yap
    test -->|geçti| incele[Başka bir sağlayıcı inceler]
    incele -->|bulgu var| yap
    incele -->|temiz| birles[Birleştirme]
    birles -->|rapor| chef
```

Bilgisayarındaki küçük bir arka plan hizmeti durumu (SQLite), ajan oturumlarını ve kota
bilgisini tutar; terminali kapatmak hiçbir şeyi durdurmaz. Bir görevin ne kadar
inceleneceği önemine bağlıdır: küçük işlerde inceleme yoktur, kritik işlerde plana ikinci
ve üçüncü bir görüş alınır. Ayrıntılar:
[OpenChef nasıl çalışır](https://openchef-agent.vercel.app/concepts/how-it-works/) ve
[mimari](docs/architecture.md) (İngilizce).

## Güvenmeden önce bil

- **Ajanlar senin yetkinle çalışır.** Sandbox modu dışında senin yapabildiğini yapabilirler;
  neyi sormadan yapacaklarını izin modu belirler (Claude Code ile aynı modlar ve kurallar).
  Testi olmayan bir projede işi bir inceleyiciden başkası kontrol edemez.
- **Sandbox dosyaları sınırlar, ağı değil.** İçindeki bir ajan yine de dışarı veri
  gönderebilir. `/sandbox` ile geçersin; makinenin desteklediğini `openchef doctor` söyler.
- **Platformlar:** macOS ve Linux. Windows çalışır ve her değişiklikte test edilir; ama
  Windows sandbox'ında Codex sana henüz soru soramaz
  ([#407](https://github.com/ugurboz/openchef/issues/407)).
- **Sağlayıcıların kuralları geçerlidir.** OpenChef onların değiştirilmemiş CLI'larını senin
  hesabınla çalıştırır. Limitleri bir kişinin olağan kullanımı içindir ve koşulları
  değişebilir: gece gündüz çalıştırmadan önce oku.
- Tamamı: [`docs/security.md`](docs/security.md) (İngilizce).

## Sırada ne var

Daha güçlü yalıtım için Docker desteği, winget ve Scoop paketleri, Chef'in bir proje
hakkında öğrendiklerini hatırlaması. Bkz. [yol haritası](docs/plan/roadmap.md).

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
