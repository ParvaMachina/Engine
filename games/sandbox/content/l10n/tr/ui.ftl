# İstemcinin kendi metinleri. Mesaj kimlikleri kodun ve UI tanımlarının kullandığı anahtarları izler.

## Sayılar ve tarihler
value-percent = %{ $value }
date-long = { $day } { $month } { $year }
date-value = { $when }
calendar-month-1 = Ocak
calendar-month-2 = Şubat
calendar-month-3 = Mart
calendar-month-4 = Nisan
calendar-month-5 = Mayıs
calendar-month-6 = Haziran
calendar-month-7 = Temmuz
calendar-month-8 = Ağustos
calendar-month-9 = Eylül
calendar-month-10 = Ekim
calendar-month-11 = Kasım
calendar-month-12 = Aralık

## Üst çubuk
hud-date = { $date }
hud-tick = Gün { $tick }
hud-hash = Özet { $hash }
hud-playing = Oynanan: { $name }
hud-save = Kaydet
hud-load = Yükle
hud-language = English
hud-status = { $status }
speed-pause = Duraklat
speed-resume = Sürdür
mode-political = Siyasi
mode-development = Gelişmişlik
mode-news = Haber yaşı
news-legend = Haritada haber yaşı: mavi güncel, sarı { $days } gün ve daha eski ya da bilinmiyor.
mode-debug = Hata ayıklama: { $column }

## Harita hata ayıklama sütunları
column-owner = sahip
column-kind = tür
column-development = gelişmişlik
column-population = nüfus
column-besieger = kuşatan
column-siege_days = kuşatma günü

## Eyalet paneli
province-panel = Eyalet
province-hint = Haritada bir eyalete tıklayın.
province-title = { $title }
province-line = { $kind ->
    [0] Kara
    [1] Su
   *[2] Geçilmez
  } | gelişmişlik { $development } | nüfus { $population ->
    [unknown] ?
   *[other] { $population } bin
  }
province-besieged = { $name ->
    [unknown] Kuşatma: ?
   *[other] Kuşatan: { $name }
  }
province-owner = Sahibi: { $name }
nobody = kimse
country-treasury = Hazine { $value }
country-stability = İstikrar { $value }
country-war = Savaşta: { $atWar }
tax-rate = Vergi oranı { $rate ->
    [unknown] ?
   *[other] %{ $rate }
  }
tax-down = Vergi -%2
tax-up = Vergi +%2
tax-efficiency = Vergi verimi { $value ->
    [unknown] ?
   *[other] { $value } (kaynaklar için üzerine gelin)
  }
play-as = { $name } ile oyna

## Ülke tablosu
countries-title = Ülkeler
col-country = Ülke
col-news = Haber
col-treasury = Hazine
col-tax = Vergi
col-stability = İstikrar
col-provinces = Eyalet
col-war = Savaş
war-yes = evet
war-no = hayır
news-now = güncel
news-days = { $days } gün

## Haber: başka bir ülke hakkında gösterilen, başkente ulaşma süresi kadar eskidir
value-number = { $value }
value-aged = { $value } (~{ $days } gün önce)

## İpuçları
why-not = Neden olmaz
tooltip-tax-title = Vergi verimi
tooltip-tax-body = Taban { $base } ve aşağıdaki kaynakların eklediği: toplam { $total }.
tooltip-line = { $name }: { $amount }
tooltip-line-increase = { $name }: { $amount } (artış)
tooltip-line-multiply = { $name }: x{ $amount } (çarpan)
tooltip-line-inactive = { $name }: etkin değil (olsaydı { $amount })
tooltip-line-inactive-increase = { $name }: etkin değil (olsaydı { $amount }, artış)
tooltip-line-inactive-multiply = { $name }: etkin değil (olsaydı x{ $amount })
tooltip-stage-flat = Düz toplam: taban ve düz kaynaklar = { $value }
tooltip-stage-increase = Artışlar: { $factor } ile çarpılır = { $value }
tooltip-stage-multiply = Çarpanlar: = { $value }
tooltip-stage-capped = Sınırlar içinde tutulur: { $value }
rule-line = { $expr }: { $value }
rule-yes = evet
rule-no = hayır
rule-and = ve
rule-or = veya
rule-not = değil
rule-negated = { $what } değil
rule-actor-stability = İstikrar
rule-actor-treasury = Hazine
rule-actor-tax_rate = Vergi oranı
rule-actor-at_war = Savaşta
rule-actor-capital-development = Başkent gelişmişliği
rule-actor-capital-population = Başkent nüfusu
tooltip-condition = Koşul
tooltip-amount = Miktar

## Olay penceresi
event-deadline = { $date } tarihine kadar yanıtlayın, yoksa "{ $option }" seçilir.
event-held = Oyun bunun için duraklatıldı; yanıtlayınca sürer.

## Bildirimler
notice-fired = { $date }: { $event } ({ $country })
notice-choice = { $date }: { $event } yanıtınızı bekliyor
notice-resolved = { $date }: { $event } - { $option }
notice-dropped = Bir olay zinciri yarıda kesildi: { $event }
notice-saved = { $tick }. gün kaydedildi (özet { $hash }): { $path }
notice-loaded = { $tick }. gün yüklendi (özet { $hash }): { $path }
notice-save-failed = Kayıt başarısız: { $reason }
notice-load-failed = Yükleme başarısız: { $reason }
notice-content-changed = { $count ->
    [0] Kayıt başka bir içerikle yapılmıştı; güncel içerikle yüklendi.
   *[other] Kayıt başka bir içerikle yapılmıştı ve güncellendi ({ $count } değişiklik).
}
notice-options-forgotten = Artık olmayan seçenekler geçmiş olaylardan silindi: { $options }
notice-swap = İçerik yeniden yüklendi.
notice-swap-recovered = İçerik artık hatasız yükleniyor; oyun eski hâliyle sürüyor.
notice-ui-recovered = UI tanımı artık hatasız yükleniyor.
notice-l10n-recovered = Çeviriler artık hatasız yükleniyor.
notice-swap-restart = Bir tanım ya da olay seçeneği eklendi, kaldırıldı ya da yeri değişti ({ $kinds }): uygulamak için oyunu yeniden başlatın (swap.needs_restart).
notice-swap-failed = İçerik yeniden yüklenemedi: { $reason }
notice-ui-failed = UI tanımı yeniden yüklenemedi: { $reason }
notice-l10n-failed = Çeviriler yeniden yüklenemedi: { $reason }
notice-choice-failed = Seçim reddedildi: { $reason }
save-failed-busy = emirler hâlâ sırada bekliyor; birazdan yeniden deneyin
save-failed-orders = emirler uygulanırken simülasyon hata verdi: { $error }
failure-with-more = { $first } ({ $count } sorun daha var; günlüğe bakın)

## Durum satırı
status-event-paused = Duraklatıldı: { $event } yanıtınızı bekliyor
status-tax-queued = { $name } vergisi { $rate } olarak ayarlandı (sonraki günde uygulanır)
status-no-player = Adına hareket edilecek bir ülke yok
status-select-owner = Önce sahibi olan bir eyalet seçin
status-queue-full = Komut kuyruğu dolu
status-speed-failed = Hız değiştirilemedi: { $reason }
status-devtools-stopped = Geliştirici araçları durdu: { $reason }
status-simulation-halted = Simülasyon bir hatadan sonra durdu, artık emir almıyor
status-simulation-closed = Oyun kapanıyor, artık emir almıyor
status-unknown-order = Oyunda bu türden bir emir yok: { $kind }

## Ret gerekçeleri (simülasyonun ret anahtarları)
command-not_your_country = Yalnız kendi ülkeniz için emir verebilirsiniz
command-not_your_army = O ordu sizin değil
command-not_your_province = O eyalet sizin değil
command-no_issuer = Komutun göndereni yok
tax-unknown_country = Böyle bir ülke yok
tax-out_of_range = Vergi oranı %0 ile { $max } arasında kalmalı
war-unknown_country = Böyle bir ülke yok
war-self = Bir ülke kendisine savaş açamaz
war-already_at_war = Ülke zaten savaşta
war-target_at_war = Hedef zaten savaşta
war-truce = { $who } ile ateşkes { $until } tarihine kadar geçerli
war-cannot_schedule_peace = Barış planlanamadı
war-cannot_record_opinion = Görüş kaydedilemedi
move-unknown_army = Böyle bir ordu yok
move-not_land = Ordu yalnız karaya yürüyebilir
move-already_there = Ordu zaten orada
move-no_route = Oraya giden bir yol yok
build-not_land = Yalnız karada inşa edilebilir
build-unowned = O eyaletin sahibi yok
build-no_funds = İnşaatın bedeli { $cost }
build-fully_developed = Eyalet tam gelişmiş
build-already_building = Orada zaten bir inşaat sürüyor
build-cooldown = Orada yeniden inşaat { $until } tarihinden sonra
build-cannot_start = İnşaat başlatılamadı
controller-unknown_country = Böyle bir ülke yok
choice-unavailable = Seçilecek bir şey yok
choice-unknown = Bu seçim artık yanıt beklemiyor
choice-not_owner = Bu seçim sizin değil
choice-option_unavailable = Bu seçenek şu an alınamaz
choice-cannot_resolve = Seçim uygulanamadı
sandbox-table_unavailable = Dünyada bir tablo eksik
sandbox-resource_unavailable = Dünyanın içeriği eksik

## İpucu penceresi
tooltip-unlocked = kilitlemek için tıklayın
tooltip-locked = kilitli - Esc kapatır
