<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>Tek mutfak, çok şef.</b> Zaten parasını ödediğin yapay zekâ kodlama ajanları için yerel bir orkestra şefi.
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/lisans-Apache--2.0-d97757" alt="Lisans: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/durum-geli%C5%9Ftiriliyor-e3b55b" alt="Durum: geliştiriliyor">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Türkçe</b>
</p>

> [!WARNING]
> **OpenChef aktif olarak geliştiriliyor ve henüz yayınlanmadı.** Hedefimiz **v0.1**.
> Her hafta bir şeyler değişiyor, henüz kurulum paketi yok ve pürüzler olacak. Yedeği
> olan projelerde dene ve bozulan her şeyi bize bildir.

---

OpenChef zaten kullandığın ajan CLI'larını (**Claude Code**, **Codex** ve
**Antigravity**) tek bir akışta çalıştırır: işi planlar, planı onayına sunar, her
adımı kotası kalan en uygun ajana verir, sonucu gerçek komutlarla doğrular ve işi
*başka bir sağlayıcının* ajanına inceletip düzelttirir. Bir abonelik bittiğinde iş
diğerine geçer; hepsi bittiğinde sıfırlanmayı bekler ve kaldığı yerden devam eder.

Bir projenin içinde de başlatabilirsin, herhangi bir yerden de: ev klasöründe
"openchef'e devam" demen yeterli, projeyi kendisi bulur.

Tek bir liderle konuşursun: **Chef**. Chef kodu kendisi yazmaz: seninle planlar, her
işi doğru CLI'a ve modele verir, senin sınırların içinde birden çok oturumu aynı anda
yürütür, her sonucu kontrol eder ve sana raporlar. Kendi CLI'ının kotasının son
%20'sini kendine ayırır, bu pay azaldıkça daha ucuz ayarlara geçer, bittiğinde işi
başka bir ajana devreder; böylece hiç susmaz.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="OpenChef terminal arayüzü: Codex bir adımı uygularken Claude inceliyor; sağda kotalar, görevler ve aşama ağacı">
  <br><sub>Codex bir adımı uygularken Claude (Opus) aynı adımı inceliyor. Sağda kotalar, görevler ve aşama ağacı. Gerçek bir çalıştırma, taslak değil.</sub>
</p>

## Neden

- **Bütün aboneliklerini kullan.** Claude Pro/Max, ChatGPT Plus/Pro ve Google AI
  Pro'nun her birinin sınırı var. OpenChef işi önemine ve kalan kotaya göre dağıtır,
  sınıra takılınca başka bir aboneliğe geçer, sıfırlanınca geri döner.
- **Ajanlar birbirini denetler.** Planı bir konsey eleştirir, her adımı başka bir
  sağlayıcı inceler, anlaşmazlıkları üçüncü bir sağlayıcı çözer. Tartışmanın
  derinliği senin verdiğin öneme göre ayarlanır; ucuz işler ucuz kalır.
- **Karar doğrulamanın.** Bir adım, komutu geçince (`cargo test`, `pytest`,
  `npm test` …) ve değişikliği commit'lenince biter; ajan "bitti" dediği için değil.
- **Dosyaların senin.** Git projesinde her görev kendi worktree'sinde ve dalında
  çalışır, sen memnun kalınca birleştirirsin. Git olmayan klasörlerde OpenChef her
  değişikliği gizli bir gölge depoda takip eder; `openchef undo` her şeyi geri alır.
- **Bırak ve git.** `--unattended` ile rutin istekler kurallarla onaylanır, kritik
  olanlar seni bekler; döndüğünde neler olduğunu anlatan bir rapor bulursun.
- **Senin sınırların geçerli.** Her CLI'ın aynı anda kaç oturum açacağını sen seçersin
  (`init` paketine göre önerir); dolu bir CLI, yer açılana kadar yeni iş almaz.

## Bugün neler çalışıyor

| Alan | |
|---|---|
| Ajanlar | Claude Code, Codex, Antigravity (agy): canlı oturum, devam ettirme, araya girme |
| Akış | `pipeline` (plan → onay → uygulama → inceleme → birleştirme) ve tek adımlık `run` |
| Modlar | **izole** (adımlar sırayla) ve **ekip** (bağımsız adımlar paralel, kuyrukla birleştirilir) |
| Kota | havuz başına pencereler ve sıfırlanma, öneme göre yönlendirme, devretme, sıfırlanmayı bekleme, CLI başına eşzamanlı oturum sınırı |
| İnceleme | plan konseyi, sağlayıcılar arası inceleme ve düzeltme turları, hakemlik, devre kesiciler |
| İzinler | Claude Code ile aynı modlar ve kural sözdizimi, varsayılan `acceptEdits`; sadece okuyan komutlar hiç sormaz, "bir daha sorma" proje bazında hatırlanır, rutin istekleri önce Chef karşılar, gerisi sana gelir |
| Chef | her zaman açık lider: proje başına sohbetlerde seninle konuşur, işleri kayda geçen onayınla başlatır ve birleştirir, rutin istekleri yanıtlar, takılan ajanları yönlendirir, kendine kota ayırır ve kotası bitince devreder (TUI sohbet ekranı yapım aşamasında) |
| Gözetimsiz | risk sınıfları, ertelenen istekler (`openchef deferred`), bilgisayarı uyanık tutma, `openchef report` |
| Sandbox | `--sandbox`: ajanları ve doğrulamaları işletim sistemi kısıtlar (macOS'ta Seatbelt, Linux'ta Landlock) |
| Klasörler | sadece git depolarında değil, her klasörde çalışır; `openchef undo` |
| Projeler | nerede çalıştığını hatırlar, bir projeyi her yerden adıyla bulur |
| Arayüzler | terminal arayüzü (`openchef`) ve betiklenebilir CLI; ikisi de yerel bir daemon'un istemcisi |

**Platformlar:** macOS ve Linux. Windows'ta çalışıyor, CI'da test ediliyor ve terminal
uyumu tamam (konsol karakterleri, yapıştırma, `AltGr`); sandbox'ı hâlâ tamamlanıyor.

## Hızlı başlangıç

Henüz yayın paketi yok; kaynaktan derle.

**Gerekenler:** [Rust](https://rustup.rs) (sabitlenmiş sürüm kendiliğinden kurulur),
`git` ve kurulu, giriş yapılmış en az bir ajan CLI'ı: `claude`, `codex` ya da `agy`.

```sh
git clone https://github.com/ugurboz/openchef
cd openchef
cargo install --path crates/openchef-cli --locked

openchef init      # ajan CLI'larını bulur, CLI başına oturum sayısını ve Chef'in payını sorar, ~/.openchef/config.toml dosyasını yazar
openchef doctor    # CLI'ları, girişleri, yapılandırmayı ve sandbox'ı kontrol eder
openchef           # terminal arayüzünü açar
```

TUI'de ne istediğini yazıp Enter'a bas: OpenChef işi planlar ve hiçbir şey değişmeden
önce planı sana gösterir. `/help` bütün komutları listeler; `shift+tab` izin modunu
değiştirir, `ctrl+t` izole/ekip arasında geçer, `/model` modelleri ve düşünme
seviyesini ayarlar.

Kabuktan:

```sh
openchef pipeline "giriş uç noktasına istek sınırı ekle"        # planla, onayla, uygula
openchef run --verify "cargo test" "kararsız retry testini düzelt"  # tek adım, plansız
openchef status                     # görevler ve adımları
openchef merge <görev>              # biten görevi kendi dalına al
openchef pipeline --unattended --sandbox "config yükleyiciyi taşı"   # gece boyunca
openchef deferred                   # sen yokken seni bekleyenler
openchef report <görev>             # bir görevin yaptıkları
openchef projects myapp             # bir projeyi adıyla bul
```

<p align="center">
  <img src="docs/assets/tui-done.png" width="900" alt="TUI'de biten bir pipeline: uygulama, onaylar, doğrulama, sağlayıcılar arası inceleme ve tamamlanmış aşama ağacı">
  <br><sub>Biten bir adım: her onay, doğrulama ve Opus'un incelemesi görevin olay akışında.</sub>
</p>

## Nasıl çalışır

```mermaid
flowchart LR
    you([Sen]) -->|istek| plan[Plan]
    plan --> council[Konsey eleştirisi]
    council -->|onay| impl[Worktree'de uygulama]
    impl --> verify{Doğrulama}
    verify -->|geçmedi| impl
    verify -->|geçti| review[Başka sağlayıcıdan inceleme]
    review -->|bulgu| impl
    review -->|temiz| merge[Birleştir ve commit'le]
    merge --> report([Rapor])
```

Durumu (SQLite), ajan oturumlarını ve kota tablosunu küçük bir daemon tutar; TUI ve
CLI yerel bir soket üzerinden onun istemcileridir. Git projesinde ajanlar senin
çalışma ağacına doğrudan dokunmaz: her görev bir worktree ve bir dal alır, sonucu
`openchef merge` getirir.

## Yol haritası

**v0.1 (sürüyor)**
- [x] Ajanlar, pipeline, kota yönlendirme ve devretme, sağlayıcılar arası inceleme
- [x] Terminal arayüzü, izinler, Chef, gözetimsiz mod, rapor
- [x] macOS ve Linux sandbox'ı, her klasörde görev, proje hafızası
- [x] Ofisin çekirdeği: Chef'le sohbetler, Chef'in araçları ve kayda geçen onay, Chef hiç kapanmaz, CLI başına oturum sınırı
- [ ] Ofis TUI'de: sohbet ekranı, `/settings`, `openchef chat`
- [ ] Gece boyu uçtan uca çalıştırma (sandbox varsayılanları)
- [x] Windows terminal uyumu
- [ ] Windows sandbox'ı
- [ ] Yayın: Homebrew, hazır derlenmiş dosyalar, dokümantasyon sitesi

**v0.2**
- [ ] **Docker desteği:** Docker kurulu ve bağlıysa sandbox'lı görevler otomatik olarak
  bir container'da çalışır; uzun gözetimsiz işler için daha güçlü yalıtım. Docker yoksa
  hiçbir şey değişmez: OpenChef Docker'ı asla zorunlu kılmaz.
- [ ] Windows için winget ve Scoop paketleri

**Sonra**
- Görev başına yerleşik hafif sanal makine (Virtualization.framework, KVM, Windows hypervisor)
- Ağ izin listeleri ve gerçek kimlik bilgilerini kısıtlı ortamın dışında tutma
- Dördüncü çalışma ortamı olarak OpenCode
- Masaüstü / menü çubuğu uygulaması

Ayrıntılar ve görev kartları: [`docs/plan/roadmap.md`](docs/plan/roadmap.md).

## Güvenlik notları

- OpenChef ajan CLI'larını senin bilgisayarında, senin girişlerinle çalıştırır.
  `--sandbox` olmadan senin yapabildiğin her şeyi yapabilirler; neyi sormadan
  yapabileceklerine izin modu ve senin kuralların karar verir.
- `--sandbox` dosyaları kısıtlar, ağı değil: bir ajan yine de dışarı veri
  gönderebilir. Bunu v0.2'deki Docker desteği ve sonraki ağ izin listeleri çözecek.
- Kota yoklamaları, ne kadar hakkın kaldığını göstermek için CLI'ların kayıtlı
  girişlerini okur ve belgelenmemiş kullanım uç noktalarını çağırır. Varsayılan olarak
  açıktır; `openchef quota probes off` ile kapatılır.

## Belgeler

- Mimari: [`docs/architecture.md`](docs/architecture.md)
- Kararlar ve gerekçeleri: [`docs/decisions/log.md`](docs/decisions/log.md)
- Yol haritası ve görev kartları: [`docs/plan/`](docs/plan/roadmap.md)
- Katkı (insanlar ve ajanlar için): [`AGENTS.md`](AGENTS.md), [`docs/plan/team.md`](docs/plan/team.md)

Belgeler İngilizcedir.

## Ekip

Uğur Boz, İbrahim Taşkıran ve Elif ([@elifzehraunal](https://github.com/elifzehraunal)) tarafından geliştiriliyor. OpenChef, daha önceki bir Go sürümünün Rust ile yeniden yazımıdır; o sürüm davranış referansı olarak [`ugurboz/openchef-go`](https://github.com/ugurboz/openchef-go) deposunda (`go-reference` etiketi) duruyor.

## Lisans

[Apache Lisansı 2.0](LICENSE). Bkz. [`NOTICE`](NOTICE).

OpenChef bağımsız bir projedir; Anthropic, OpenAI ya da Google ile bağlantılı değildir
ve onlar tarafından desteklenmez. Claude Code, Codex ve Antigravity sahiplerinin
ürünleridir ve senin hesaplarınla, resmi CLI'ları üzerinden kullanılır.
