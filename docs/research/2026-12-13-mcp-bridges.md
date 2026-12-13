# MCP köprüleri: ne öğrendik, bizim yöntemle kıyas (2026-12-13)

> Taslak: bakımcıyla birlikte okunup karar verilecek. Karar verilen maddeler İngilizce
> D-kaydı olarak `docs/decisions/log.md`'ye geçer, bu dosya araştırma notu olarak kalır.

İncelenen altı açık kaynak proje, bir ajan CLI'ını başka bir ajana **MCP aracı** olarak
sunuyor. Kodlarını almıyoruz (bazılarının lisansı belirsiz: `gemini-mcp-tool` ve
`qwen-mcp-tool` "NOASSERTION", `codex-mcp-server` lisanssız). Yalnızca mimari fikirlere
baktık.

| Proje | Dil, lisans | Ne yapıyor |
|---|---|---|
| jamubc/gemini-mcp-tool (★2.3k) | TS, belirsiz | Gemini CLI ve agy'yi `ask-gemini` aracıyla çağırır; büyük çıktıyı parçalara böler |
| tuannvm/codex-mcp-server (★650) | TS, lisanssız | Codex'i `codex exec` ile çağırır; oturum kimliği tutar, devam ettirir |
| Boulea7/agy-mcp (★26) | Python, MIT | agy/Gemini köprüsü: denetçi, iş kuyruğu, sır temizleme, yedek arka uç |
| AlaeddineMessadi/opencode-mcp (★170) | TS, MIT | `opencode serve` HTTP API'si üzerinden oturum, iş, sağlayıcı araçları |
| johnneerdael/multiplatform-cursor-mcp (★70) | TS, MIT | Cursor **editörünü** pencere ve klavye otomasyonuyla yönetir (Ocak 2025'ten beri güncellenmiyor) |
| jeffery9/qwen-mcp-tool (★30) | TS, belirsiz | gemini-mcp-tool'un Qwen'e uyarlanmış hali |

## Temel fark: "tek seferlik çağrı" ve "yönetilen oturum"

Altısı da aynı kalıbı kullanıyor: her çağrıda CLI'ı **yazdırma modunda** (`-p`, `exec`)
bir kez çalıştırıyor, çıktısını metin olarak geri veriyor. Onayları ya CLI'ın kendi
modu yapıyor ya da onay hiç yok (yolo). Biz ise ajanla uzun ömürlü bir oturum açıyoruz
(ACP veya stream-json). Her araç çağrısı olay olarak bize geliyor, her izin isteği
bizim onay sistemimizden geçiyor, ajan sandbox'ta çalışıyor ve kota ölçülüyor.

**Kıyas:** Orkestrasyon için bizim yöntemimiz açıkça daha iyi. Onlarınki "bir ajan diğerine
soru sorsun" senaryosu için basit ve yeterli, ama ajanın ne yaptığını göremiyor, isteklerini
denetleyemiyor ve onu sınırlayamıyor. D-094'te Chef'e verdiğimiz yetkiyi ancak bu görünürlük
sayesinde güvenle verebiliyoruz. **Öneri: yöntemimizi değiştirmeyelim.**

## Bizim için değerli fikirler

### 1. Yeteneği `--help`'ten keşfet, "kendiliğinden emekli olan" yedek yol (gemini-mcp-tool)
`agyCapabilities.ts`, kurulu `agy`'nin `--help` çıktısını tarıyor (`--output-format json`,
`--conversation` var mı). Her yetenek varsayılan olarak **yok** sayılıyor. CLI
güncellenip bayrak ortaya çıktığında daha temiz yola kendiliğinden geçiyor; kodda
değişiklik gerekmiyor.

- **Bizde:** sürüm numarasına bakıyoruz (#494). Ölçülmemiş Cursor sürümünü
  "desteklenmiyor" diye işaretliyoruz.
- **Kıyas:** Onlarınki daha esnek. Cursor 2026.x'te `cursor-agent usage` komutunun prompt
  sanılması (#482), "komutu yalnız `--help` onu listeliyorsa çalıştır" kuralıyla
  önlenirdi. Bizimki daha güvenli: tanımadığımız sürümü hiç sürmüyoruz.
- **Öneri:** ikisini birleştirelim. Doctor ve giriş kontrolü bir alt komutu ancak
  `--help` onu listeliyorsa çalıştırsın. D-095'in 2c adımındaki yoklama zaten aynı
  fikir. Küçük bir değişiklik.

### 2. Davranış değişikliğini sessiz bırakma (gemini-mcp-tool `onNotice`)
Her arka uç ne yapamadığını açıkça bildiriyor: `supportsModelSelection`,
`sandboxIsolatesToolExecution`. Örneğin model seçimi yok sayılırsa ("agy print mode
yalnız Flash") araç bunu cevabın başına yazıyor.

- **Bizde:** bir CLI modeli listeleyemezse Chef'e "modeli olduğu gibi alıyorum"
  diyoruz (D-092). Ama ajan istenen modeli sessizce başka bir modelle değiştirirse bunu
  fark etmiyoruz.
- **Öneri:** oturum açılınca ajanın bildirdiği gerçek modeli (`configOptions` içindeki
  `model.current_value`) istenenle karşılaştıralım. Farklıysa Chef'e ve görev geçmişine
  bir not düşelim. Küçük, ama Chef'in model seçiminin (D-092, D-096) güvenilirliği için
  önemli.

### 3. Sırları temizleme (agy-mcp `SafetyPolicy`)
İki katmanı var:
- Alt süreç başlamadan önce ortamdan uzun bir sır listesini siliyor: `GITHUB_TOKEN`,
  `GH_TOKEN`, `AWS_*`, `HF_TOKEN`, `SLACK_*`, `STRIPE_API_KEY` ve benzerleri.
- Dışarı çıkan her metinde (hata, log, cevap) PEM anahtarlarını, JWT'leri, `Bearer`
  başlıklarını ve `AKIA…` erişim anahtarlarını maskeliyor; kullanıcı yollarını `~/`
  ile değiştiriyor.

- **Bizde:** `env.rs` yalnızca **faturalama** değişkenlerini siliyor (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY` vb.). `GITHUB_TOKEN`, `AWS_SECRET_ACCESS_KEY` gibi değişkenler ajanın
  ortamına olduğu gibi geçiyor. Loglarda ve `raw.jsonl`'de maskeleme yok.
- **Kıyas:** Onlarınki daha iyi. D-094'ten sonra bu daha da önemli: Chef dışarı veri
  gönderen isteklere kendisi karar veriyor. Ortamda bir `GITHUB_TOKEN` varsa, kandırılmış
  bir ajan onu yükleyebilir. `git push` OpenChef'in kendi adımı olduğu için ajanların
  bu token'lara ihtiyacı yok.
- **Öneri (önemli):**
  1. Ajan oturumlarının ortamından genel sır değişkenlerini de silelim. Liste koda
     gömülü olsun, kullanıcı `[permissions]` altında istisna verebilsin.
  2. Chef'e gösterilen ajan çıktısında ve raporlarda sır kalıplarını maskeleyelim.
     `raw.jsonl` ham kalsın: hata ayıklama için gerekli ve yalnız kullanıcının
     makinesinde duruyor.

  v0.1'den önce yapılmaya değer bir güvenlik işi.

### 4. Otomatik yedek arka uç (agy-mcp `routing.py`)
`backend = "auto"` önce agy'yi deniyor. agy sağlıksızsa (kurulu değil, giriş yok,
`--print` yok) Gemini CLI'a düşüyor ve neden düştüğünü uyarı olarak bildiriyor.

- **Bizde:** yönlendirici kota ve sağlık durumuna göre başka ajana geçiyor (D-062,
  D-063), ret nedenlerini de listeliyor. Bu daha genel bir çözüm.
- **Öneri:** Yeni bir şey gerekmiyor. Ama D-095 ile aynı model iki yoldan gelebiliyor
  (agy ve ACP üzerinden Gemini CLI). Biri çalışmazsa diğerine geçmek, yönlendiricinin
  zaten yaptığı şey; ikisini aynı "aile" olarak işaretlemek D-096 kartlarına
  eklenebilir.

### 5. İş gözlemi: zaman aşımı işi durdurmaz (opencode-mcp `job-contract`)
`maxDurationSeconds` yalnızca **gözlemi** sınırlıyor; iş arka planda sürüyor ve sonra
tekrar okunabiliyor.

- **Bizde:** görevler zaten arka planda koşuyor, Chef `task_status` ile okuyor. Eşdeğer.
  Değişiklik önermiyorum.

### 6. Sağlık kontrolüyle eski sürümü tanıma; Windows'ta süreç ağacını öldürme (opencode-mcp)
- Sunucu sağlık uç noktasından 1.x sürümünü ayırt ediyor. Biz aynı işi `--version` ile
  yapıyoruz (#494). Eşdeğer.
- Windows'ta süreci `taskkill /T /F` ile ağacıyla birlikte öldürüyor. Bizde bunu
  Job Object yapıyor (D-051), bu daha sağlam. İbo'nun gördüğü `opencode serve --service`
  süreci ise bizim başlatmadığımız bir arka plan süreci; onu kimse öldürmüyor (#488
  notu). **Öneri:** doctor, OpenCode'un arka planda bıraktığı sunucuyu bildirsin.
  Öldürmesin; o kullanıcının süreci.

### 7. Büyük çıktıyı parçalara bölme (gemini-mcp-tool `changeMode`, `fetch-chunk`)
Gemini'nin uzun cevabını önbelleğe koyup parça parça getiriyor ve düzenleme önerilerini
yapılandırılmış "şunu şununla değiştir" bloklarına çeviriyor.

- **Bizde:** ajan dosyaları kendisi düzenliyor. Chef ajanın son cevabını (`agent_said`)
  okuyor. Çok uzun bir cevap Chef'in bağlamını doldurabilir.
- **Öneri:** düşük öncelik. `agent_said` belli bir uzunluğu aşarsa kısaltılsın; Chef
  devamını gerekirse `task_status` ile istesin.

### 8. Oturum deposu sınırları (codex-mcp-server)
Bellekte en fazla 100 oturum tutuyor, 24 saatlik ömür veriyor, oturum kimliklerini
desenle doğruluyor.

- **Bizde:** SQLite'ta kalıcı depo var, temizlik ise #252'de (30 gün) planlı. Bizimki
  daha sağlam. #252 ile yetinelim.

### 9. Editör otomasyonu (multiplatform-cursor-mcp)
Pencere odağı, klavye ve fare otomasyonuyla Cursor editörünü yönetiyor. Kırılgan ve
OS'a bağımlı, üstelik bir yıldır güncellenmiyor. **Öneri:** almıyoruz. Cursor'u CLI
üzerinden sürmek (D-091, #482) doğru yol.

## Karar için özet

| # | Fikir | Bizimki mi, onlarınki mi daha iyi | Öneri | Büyüklük |
|---|---|---|---|---|
| 3 | Sır değişkenlerini silme ve çıktıda maskeleme | **onlarınki** | v0.1'den önce yapalım | orta |
| 1 | Alt komutu `--help`'te varsa çalıştırma | birleşim | 2c yoklamasıyla birlikte | küçük |
| 2 | İstenen model ile gerçek modeli karşılaştırma | onlarınki | D-096 ile birlikte | küçük |
| 6 | Arka planda kalan OpenCode sunucusunu bildirme | — | doctor notu | küçük |
| 7 | Uzun `agent_said`'i kısaltma | — | sonra | küçük |
| — | Tek seferlik çağrı modeli | **bizimki** | değiştirmeyelim | — |
| 4, 5, 8 | Yedek arka uç, iş gözlemi, oturum deposu | bizimki eşdeğer ya da daha iyi | yok | — |
| 9 | Editör otomasyonu | — | almıyoruz | — |

Bakımcıyla karar verilecek sorular:
- 3. madde v0.1'e girsin mi?
- Silinecek sır listesine istisna verilebilsin mi?
- Maskeleme Chef'in gördüğü metinle sınırlı mı kalsın, raporlara da uygulansın mı?
