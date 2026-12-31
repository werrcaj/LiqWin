<p align="center"><img src="assets/app.png" width="120" alt="LiqWin simgesi"></p>
<h1 align="center">LiqWin</h1>
<p align="center">Windows görev çubuğunun yerine geçen, yüzen sıvı cam bir dock.</p>
<p align="center">
  <img src="https://img.shields.io/badge/durum-beta-F59E0B" alt="Durum: beta">
  <img src="https://img.shields.io/badge/Windows-11-0078D4" alt="Windows 11">
  <img src="https://img.shields.io/badge/Rust-wgpu-B7410E" alt="Rust, wgpu">
  <img src="https://img.shields.io/badge/diller-9-7A46E8" alt="9 dil">
  <img src="https://img.shields.io/badge/lisans-MIT-2EA44F" alt="MIT lisansı">
</p>
<p align="center"><a href="https://github.com/werrcaj/LiqWin/releases/latest/download/LiqWin-Setup.exe"><img src="docs/download-tr.png" width="290" alt="Windows 11 için indir"></a></p>
<p align="center"><a href="#neler-yapar">Özellikler</a> · <a href="#kurulum">Kurulum</a> · <a href="#kaynak-kullanımı">Kaynak kullanımı</a> · <a href="#gizlilik">Gizlilik</a> · <a href="#derleme">Derleme</a> · <a href="../../releases">Tüm sürümler</a> · <a href="README.md"><b>English</b></a></p>

<p align="center"><img src="docs/hero-tr.png" width="880" alt="Masaüstünün üstünde dock, altında şarkı sözlü müzik kartı ve bildirim kartı"></p>

> [!NOTE]
> **LiqWin beta aşamasında.** Geliştirildiği bilgisayarda her gün çalışıyor ama başka bilgisayarlarda pek denenmedi. Hatalar çıkabilir; gördüğünü [Issues](../../issues) bölümüne yaz.

## Neler yapar

<table>
<tr><td nowrap>🫧 <b>Sıvı cam</b></td><td>Arkasındaki masaüstünü canlı olarak büker ve bulanıklaştırır. Saydamlık, bulanıklık, kırılma, renk ve şekil ayarlanabilir.</td></tr>
<tr><td nowrap>🚀 <b>Uygulamalar</b></td><td>Sabitlenen ve açık uygulamalar, pencere önizlemeleri (küçültülmüş pencereler dahil), atlama listeleri, sürükleyerek sabitleme ve sıralama, tekerlekle uygulama sesi.</td></tr>
<tr><td nowrap>🔎 <b>Kendi Başlat menüsü</b></td><td>Uygulama, ayar ve dosya arar. Düğmeye sağ tıklayınca sistem araçları açılır. Düğmesi istediğin rengi veya fotoğrafı alır.</td></tr>
<tr><td nowrap>⌨️ <b>Windows tuşu</b></td><td>Tek basınca ne yapacağını seç: Başlat, Windows'un kendi Başlat'ı, masaüstünü göster, Görev Görünümü, uygulama aç veya hiçbir şey.</td></tr>
<tr><td nowrap>🧩 <b>Kutucuklar</b></td><td>İşlemci, bellek, ekran kartı, pil, ses, ağ, bildirimler, saat, takvim, zamanlayıcı, hava durumu, pano geçmişi, son dosyalar, ekran süresi, USB çıkarma ve dahası.</td></tr>
<tr><td nowrap>🎵 <b>Müzik</b></td><td>Kapak, denetimler ve şarkıyı izleyen sözler.</td></tr>
<tr><td nowrap>🐱 <b>Dock'ta resim</b></td><td>GIF, video veya fotoğraf; küçük bir düzenleyicisiyle.</td></tr>
<tr><td nowrap>🌍 <b>9 dil</b></td><td>English, Türkçe, Deutsch, Español, Français, Português (Brasil), Русский, 简体中文, 日本語.</td></tr>
</table>

### Başlat menüsü

<p align="center"><img src="docs/startmenu.png" width="640" alt="Dock'un altında Başlat menüsü: arama kutusu, sabitlenenler, önerilen dosyalar, tüm uygulamalar, kullanıcı ve güç düğmesi"><br><sub>Sabitlenenler, son dosyalar ve tüm uygulamalar. Aramak için yaz; simgeleri sürükleyerek sırala.</sub></p>

### Kartlar

<p align="center"><img src="docs/cards.webp" width="880" alt="Kutucuklara tıklandıkça kartlar sırayla açılıyor"><br><sub>Müzik, sistem, ses, arka plan uygulamaları, ağ, bildirimler ve takvim; her biri bir tıkla açılır.</sub></p>

<p align="center"><img src="docs/cards.png" width="840" alt="Bildirimler, sözlü müzik, sistem yükü, hava durumu, zamanlayıcılı takvim ve güç kartları"></p>

### Hareketli

<p align="center"><img src="docs/dock.gif" width="880" alt="İmleç dock'un üzerinden geçiyor"></p>

<p align="center"><img src="docs/start.webp" width="640" alt="Başlat düğmesi patlıyor, başka renkte dönüyor ve fotoğraf olarak zıplıyor"><br><sub>Başlat düğmesi: kendi resmi, istediğin renk veya fotoğraf; tıklama animasyonu seçilebilir.</sub></p>

| Küçültme ve geri açma | Pencere sürükleme |
| --- | --- |
| <img src="docs/minimize.webp" width="400" alt="Pencere dock simgesine akıyor ve geri geliyor"> | <img src="docs/drag.webp" width="400" alt="Sürüklenen pencere kumaş gibi dalgalanıyor"> |

| Müzik ve sözler | Bildirimler |
| --- | --- |
| <img src="docs/music.webp" width="440" alt="Şarkı çaldıkça sözler doluyor"> | <img src="docs/notifications.webp" width="300" alt="Bildirimler geliyor ve temizleniyor"> |

### Ayarlar

| Cam | Görünüm |
| --- | --- |
| <img src="docs/glass.png" alt="Cam ayarları"> | <img src="docs/appearance.png" alt="Görünüm ayarları"> |
| **Windows tuşu ve tıklamalar** | **Resim düzenleyici** |
| <img src="docs/behaviour.png" alt="Davranış ayarları"> | <img src="docs/editor.png" alt="Dock resmi düzenleyicisi"> |

<sub>Dock, Başlat menüsü ve açılan kartlar, uydurma içerikle çalışan dock'tan alındı; aynı anda tek kart açıldığı için ilk resim iki görüntünün birleşimidir. Diğer resimleri uygulama örnek verilerle kendisi çizdi; küçültme animasyonu yarı hızda gösteriliyor. Resimler İngilizce, uygulama Türkçe de çalışır.</sub>

## Kurulum

<img src="docs/setup.webp" width="300" align="right" alt="Kurulum penceresi">

1. [`LiqWin-Setup.exe`](https://github.com/werrcaj/LiqWin/releases/latest/download/LiqWin-Setup.exe) dosyasını indirip çalıştır.
2. Dili seç ve **Kur** düğmesine bas.
3. Windows yönetici izni ister. Dock, yönetici olarak açılan uygulamaların pencerelerini de yönetebilmek için yükseltilmiş çalışır; dock'tan açtıkların normal haklarla çalışır. Kendi hesabın yönetici olmalı: LiqWin, izni veren hesaba kurulur.

Dosya imzasız olduğu için Windows SmartScreen uyarabilir.

Dock hazır ayarlarla açılır, Windows görev çubuğunu gizler ve oturum açınca başlar. Hepsi masaüstündeki **LiqWin Settings** kısayolundan değişir. Dock kapanınca görev çubuğu geri gelir.

Güncellemek için yeni `LiqWin-Setup.exe` dosyasını çalıştır; ayarların kalır. Kaldırmak için Ayarlar > Uygulamalar > Yüklü uygulamalar bölümünü kullan.

<br clear="both">

## Gereksinimler

- Windows 11, 64 bit. Burada geliştirilip denendi.
- Windows 10 sürüm 2004 ve sonrası çalışabilir ama denenmedi. Farklar olabilir: Windows 10 bu tür pencerelere yuvarlak köşe ve akrilik çizmez, arka plan uygulamaları listesi de kısmen Windows 11'e dayanır.
- Windows 7 ve 8 desteklenmez: dock, DirectX 12 ve Windows 10 özellikleri ister.
- Bazı hile korumaları, oyunları çalışırken programların gönderdiği tuşları engeller (Counter-Strike 2 ve FACEIT'te görüldü). O sırada dock'tan sanal masaüstü değiştirmek oyun kapanana kadar işe yaramaz; daha az kullanılan Windows tuşu kısayollarında tuşu önce yarım saniye basılı tutmak gerekir.

## Kaynak kullanımı

| | İşlemci | Ekran kartı | Bellek | Ekran kartı belleği |
| --- | --- | --- | --- | --- |
| **Boşta**, dock'taki video oynarken | %0,1 | %0,3 | 137 MB | 127 MB |
| **En yoğun**, saniyede 240 kez çizerken | %1 | %2,3 | 136 MB | – |

Tüm işlemcinin ve ekran kartının payıdır; Windows 11, 8 çekirdekli masaüstü işlemci, orta seviye ekran kartı ve 2560 × 1440, 240 Hz ekranda ölçüldü. Daha yavaş bilgisayarda sayılar yükselir. Tam ekran oyun öndeyken dock camı, göstergeleri ve müzik efektlerini durdurur. Diskte yaklaşık 60 MB yer kaplar.

## Gizlilik

Hesap, telemetri ve otomatik güncelleme yok. Ayarlar ve kullanım sayıları `%APPDATA%\LiqWin` içinde kalır. Dock yalnız şunlar için internete bağlanır:

| Özellik | Gönderilen | Nereye |
| --- | --- | --- |
| Şarkı sözleri (oynatıcı açıkken; kapatılabilir) | şarkı ve sanatçı adı | lrclib.net, music.163.com |
| Hava durumu (yalnız şehir yazılırsa) | o şehrin adı, sonra koordinatları | open-meteo.com |

Arama kutusuna yazılan web araması veya adres tarayıcında açılır; arama Bing ile yapılır.

## Derleme

[Rust](https://rustup.rs) (MSVC araç zinciri) ve Windows SDK gerekir.

```powershell
.\build.ps1    # dist\LiqWin-Setup.exe
cargo test
```

`installer/defaults` ilk ayarları ve resimleri tutar.

### Çeviriler

`lang/<kod>.txt` her satırda bir `İngilizce<TAB>çeviri` tutar. Eksik satırlar İngilizce görünür. Yeni dil için dosyasını ve `src/i18n.rs` içindeki satırını ekle.

## Teşekkür ve lisans

- Bazı bölümler [WinGlass](https://github.com/Ayoub-Yone/WinGlass)'tan uyarlandı (MIT, `LICENSE-WinGlass`).
- Cam gölgelendirmesi Charles Yin'in liquid-glass-studio çalışmasına dayanır (MIT, `LICENSE-liquid-glass-studio`).
- `vendor/egui-wgpu`, [egui](https://github.com/emilk/egui) içindeki egui-wgpu'nun değiştirilmiş kopyasıdır (MIT veya Apache-2.0).

LiqWin'in Microsoft ile veya resimlerde simgesi görünen uygulamaların yapımcılarıyla bağı yoktur. Adlar ve simgeler sahiplerine aittir.

LiqWin'in kendisi [MIT lisansı](LICENSE) altındadır.
