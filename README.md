<h1 align="center">nevar</h1>
<p align="center">Arkadaşlar arasında sesli sohbet. Sunucu yok, hesap yok.</p>

---

*FUCK* `discord, teamspeak, stoat`<br>
stoat berbat çalışıyor, delay var. discord TR'de yasaklı. teamspeak kötü UI ve paralı.

**nevar** en basiti: neredeyse hiç RAM yemez, anlıktır, hafiftir, gerçek zamanlı konuşma gibi hissettirir. Bilgisayarlar birbirine doğrudan ve uçtan uca şifreli bağlanır.

> [!WARNING]
> Sadece Windows'ta çalışır.

## Neler var

- **Odalar.** Discord'daki kanal mantığı ama sunucusuz. Odaya girersin, içeride kim varsa konuşursun, kimseyi aramana gerek yok. Herkes istediği kadar oda kurar, arkadaşlarını davet eder, davet edilen kabul edince içeri girer.
- **Oda sohbeti.** Her odanın kendi yazışması var. Sen kapalıyken yazılanlar, açınca odadaki herhangi birinden sana gelir. Sunucu yok, mesajlar üyelerin kendi bilgisayarlarında duruyor.
- **Görsel, ses, dosya.** Sohbete sürükle bırak, Ctrl+V ile ekran görüntüsü yapıştır ya da ataçtan seç, 2 GB'a kadar. Görseller ve sesler kendi iner, gerisi tıklayınca. Atan kişi kapalı olsa bile dosyayı daha önce almış biri açıksa ondan gelir. Odada paylaşılan her şey **Medya** sekmesinde toplanıyor.
- **Görüşmede sohbet.** Görüşme ekranından çıkmadan odanın ya da konuştuğun kişinin sohbetini açıp kapatabiliyorsun.
- **Kurucu ve moderatörler.** Odayı kuran yönetir, istediğini moderatör yapar. Moderatörler insan ekleyip çıkarabilir, kurucuya dokunamaz.
- **Arama.** Birebir ya da 10 kişiye kadar grup araması. Aradığını odaya da çağırabilirsin.
- **Müzik paylaşımı.** Spotify'ı ya da sesi çıkan herhangi bir uygulamayı görüşmeye stereo verirsin.
- **Oyun içi panel.** Oyunun üstünde kim konuşuyor görürsün, kısayolla susturur, sesini kaparsın. Hiçbir şey oyuna enjekte edilmez, anti-cheat'e takılmaz.
- **Mesajlar.** Arkadaşlarla birebir yazışma, dosya da atılıyor. Arkadaşın kapalıyken yazdığın mesaj "bekliyor" diye durur, ikiniz de açık olduğunuz an gider. Arada bağlantı koparsa da kaybolmaz.

> [!NOTE]
> 0.6 eski sürümlerle konuşamaz, herkes güncellesin. Güncelleme zaten kendi geliyor. Eski sürümdeki arkadaşının yanında "eski sürüm" yazar.

## Kurulum

[Releases](../../releases/latest) sayfasından `nevar_..._x64-setup.exe` dosyasını indirip çalıştır. Windows "bilinmeyen yayıncı" uyarısı verirse **Ek bilgi → Yine de çalıştır**. Yeni sürümler uygulama içinden otomatik gelir.

## Nasıl çalışır

- **Ağ:** [iroh](https://iroh.computer). Eşler public key ile bağlanır; NAT hole punching doğrudan yol açar, olmazsa iroh'un public relay'leri devreye girer. Uçtan uca QUIC/TLS.
- **Odalar:** Sunucu olmadığı için odanın kaydını her üye kendisi tutuyor. Kim davet etti, kim girdi, kim moderatör, hepsi imzalı değişiklikler halinde saklanıyor. Üyeler bağlandıkça bunları birbirine aktarıyor, herkes aynı sırayla işleyip aynı sonuca varıyor. İmza olduğu için kimse sahte bir değişiklik yayamıyor. Oda mesajları da aynı mantıkla: herkes kendi mesajlarını numaralayıp imzalıyor, bağlanınca "bende şuna kadar var" deniyor, eksikler tamamlanıyor. Birebir mesajlar da numaralı: bağlanınca iki taraf "senden şuna kadar aldım" diyor, eksikler o an gidiyor.
- **Dosyalar:** Her dosya içeriğinin BLAKE3 hash'iyle tanınıyor, bu yüzden dosya kimdeyse ondan istenebiliyor. Aktarım yarıda kalırsa kaldığı yerden devam ediyor, sonunda hash tutuyor mu diye kontrol ediliyor. Dosyalar uygulama klasöründe normal dosya olarak duruyor; 5 GB'ı geçince en eski kullanılanlar siliniyor.
- **Ses:** Opus (libopus), 32 kbps, 20 ms frame'ler halinde QUIC datagram'ları üzerinden. Adaptif jitter buffer, FEC ile kurtarma ve kayıp gizleme.
- **Ses işleme:** WebRTC AEC3 yankı engelleme ve AGC2 ([sonora](https://crates.io/crates/sonora) ile), RNNoise gürültü bastırma ve ses algılama ([nnnoiseless](https://crates.io/crates/nnnoiseless) ile).
- **Uygulama:** Tauri 2 + React/TypeScript. Tüm ağ ve ses kısmı Rust'ta.

## Yapı

| Klasör | İçerik |
|---|---|
| `crates/nevar-core` | Ağ, ses hattı, arkadaş, arama ve oda servisi |
| `crates/nevar-cli` | Komut satırı test aracı (ağ testi, arama) |
| `app/` | Masaüstü uygulaması (Tauri) |

## Geliştirme

Gerekenler: Rust, Node + pnpm, Visual Studio C++ Build Tools (CMake ile; bkz. `.cargo/config.toml`).

```bash
cd app
pnpm install
pnpm tauri dev
```

Testler (bazıları internet ister, gerçek node'lar başlatır):

```bash
cargo test -p nevar-core
```

### Test botu

Uygulamayı tek başına denemek için sahte bir arkadaş. Uygulamanın gerçek servisini sanal bir ses kartıyla çalıştırır: arkadaşlık isteğini kabul eder, aramaları açar, sesini 1,5 sn sonra geri okur, mesajlara cevap verir; seni arayabilir, müzik paylaşabilir, kötü ağ taklidi yapabilir. Görüşmeyi o başlattıysa seni susturabilir ya da çıkarabilir.

Odalarda da çalışır: davetleri kendisi kabul eder, sen odaya girince o da girer, herkes çıkınca o da çıkar. Oda sohbetinde içinde "bot" geçen mesajlara cevap verir. `oda yaz <mesaj>` ile odaya yazar, `oda resim` / `oda dosya` ile test resmi ya da dosyası atar, `oda kur <ad>` ile kendisi oda kurup seni davet eder.

```bash
cargo run --release -p nevar-cli -- bot
```

Yazdığı kodu "Arkadaşının kodunu yapıştır" kutusuna yapıştır, komutlar için terminaline `yardım` yaz. Grup araması için ikinci bir botu `--profile 2` ile başlatıp görüşmeye ekle.
