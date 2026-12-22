---
title: Hızlı başlangıç
description: OpenChef'i yapılandırın, Şef'e ne istediğinizi söyleyin, planı onaylayın ve sonucu alın.
---

:::note[Henüz yayınlanmadı]
OpenChef'in ilk sürümü (v0.1) yolda. Çıkana kadar paket yok; OpenChef'i kaynaktan derleyin:
`cargo install --git https://github.com/ugurboz/openchef --locked openchef`
([Rust](https://rustup.rs) ve `git` gerekir). Aşağıdaki komutlar sürümle birlikte çalışır.
:::

## 1. Yapılandırmayı oluşturun

```sh
openchef init
```

`init`, `PATH` üzerindeki ajan araçlarını (`claude`, `codex`, `agy`, `opencode`, `cursor-agent` ve ACP konuşan diğerleri) bulur, giriş
durumlarını kontrol eder, her hesabın hangi planda olduğunu sorar ve her abonelik için bir
havuz, her havuz için birkaç ajan içeren `~/.openchef/config.toml` dosyasını yazar. Plan
kullanımını görmek için OpenChef'in araçlarınızın girişlerini okuyup okuyamayacağını da
sorar ([kota yoklamaları](../../concepts/quota/)).

Dosyayı yazmadan önizleyin ya da soruları bayraklarla cevaplayın:

```sh
openchef init --dry-run
openchef init --plan claude=max --plan codex=plus --quota-probes on
```

Ardından her şeyin kullanılabilir olduğunu kontrol edin:

```sh
openchef doctor
```

## 2. Şef'e ne istediğinizi söyleyin

Bir proje klasöründe (bir git deposu ya da herhangi bir klasör) terminal arayüzünü açın:

```sh
openchef
```

Lider ajan olan Şef'le konuşursunuz. Şef küçük düzeltmeleri klasörünüzde kendisi yapar,
daha büyük işleri diğer ajanlara verir. Ne istediğinizi söyleyin:

```text
add a --verbose flag to the CLI
```

OpenChef, çalışmıyorsa arka plan hizmetini başlatır. Şef küçük ve net bir isteği tek
adımlı bir görev olarak, projenin test komutuyla birlikte başlatır. Daha büyük bir iş ya da
önce görmek istediğiniz bir iş ("önce planla") bir plan alır. İş, yeni bir
`openchef/<görev>` dalındaki ayrı bir çalışma ağacında yapılır; böylece kendi çalışma
kopyanıza dokunulmaz. Ajan bitirince kontrolü OpenChef kendisi çalıştırır: başarısız olursa
aynı ajan oturumuna bir sonraki tur olarak döner, geçerse görev dalına commit edilir.

Terminal arayüzü olmadan da aynısı kabuktan çalışır:

```sh
openchef chat "add a --verbose flag to the CLI"
```

Arayüzü kapatmak yalnızca ondan ayrılmaktır; iş arka plan hizmetinde sürer:

```sh
openchef status            # görevler ve durumları
openchef logs <görev> -f   # olayları yeniden izle
openchef cancel <görev>    # durdur
openchef -c                # bu klasördeki son Şef sohbetini yeniden aç
```

## 3. Planlayın, onaylayın, inceletin

İşi başlamadan görmek istediğinizde plan isteyin; bir hata pahalıya patlayacaksa "dikkatli
yap" deyin (daha derin inceleme, daha güçlü ajanlar):

```text
add rate limiting to the public API; plan it first
```

Bir planlayıcı ajan depoyu salt okuma modunda okur ve her birinin kendi dosyaları,
doğrulama komutu ve önemi olan en fazla yedi adım önerir. Önemli işlerde önce başka bir
sağlayıcının ajanı planı eleştirir. Plan terminal arayüzünde bir kutuda açılır; orada
onaylar, düzenleyicinizde değiştirir ya da Şef'e neyin değişmesini istediğinizi
söylersiniz. Kabuktan:

```sh
openchef plan <görev>            # planı oku
openchef plan edit <görev>       # $EDITOR ile değiştir
openchef plan approve <görev>    # çalıştır
openchef plan reject <görev> "çok geniş"
```

Onaylanan her adım yazılır, doğrulanır ve önemine göre başka bir sağlayıcının ajanı
tarafından incelenir ([inceleme ve tartışma](../../concepts/review/)).

## 4. Ajanları yanıtlayın

Bir ajan kurallarınızın karara bağlamadığı bir izin istediğinde ya da size bir soru
sorduğunda, istek tek bir kuyrukta bekler:

```sh
openchef approvals
openchef approve <id>
openchef deny <id> "use the existing helper instead"
openchef answer <id> "yes, keep the old flag as an alias"
```

Cevaplanmayan istekler 15 dakika sonra reddedilir.

## 5. Sonucu alın

Bir görev bitip doğrulandığında Şef onu kendisi dalınıza birleştirir ve size neyin
değiştiğini anlatır (`[chef] merge = "auto"`, varsayılan). Dalınıza adım başına değil,
temiz commit'ler gelir. İşi kendiniz almak için `config.toml` içinde
`[chef] merge = "ask"` ayarlayın:

```sh
git log --stat main..openchef/<görev>
openchef merge <görev>
openchef report <görev>     # adımlar, kontroller, incelemeler, onaylar
```

`merge`, izlenen dosyalardaki commit edilmemiş değişiklikleri reddeder ve bir çakışmada
temiz biçimde geri çekilir. git olmayan bir klasörde iş klasörün kendisine yazılır ve
`openchef undo <görev>` onu eski haline getirir.
