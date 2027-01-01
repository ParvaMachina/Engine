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
mode-price = Fiyat: { $good }
mode-population = Nüfus
map-legend = { $legend }
legend-price = Haritada { $good } fiyatı (haberin ulaştığı kadarıyla): parlak daha pahalı, tepe taban fiyatın iki katı ve üstü; koyu mavi bilinmiyor. Sonraki mal için düğmeye yeniden basın.
legend-population = Haritada eyalet başına nüfus (haberin ulaştığı kadarıyla): parlak daha kalabalık, tepe { $top } bin ve üstü; koyu mavi bilinmiyor.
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
   *[other] { $population }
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

## Yan paneller: ülke tablosu, pazar, nüfus ve bütçe
plain-text = { $text }
tab-countries = Ülkeler
tab-market = Pazar
tab-population = Nüfus
tab-budget = Bütçe
population-thousands = { $value } bin

## Pazar paneli
market-title = Pazar: { $region }
market-none = Burada pazar yok
market-news-now = Fiyatlar güncel.
market-news-old = Fiyatlar { $days } günlük.
market-news-unknown = Fiyatlar: ?
market-note = Arz ve talep: son üç aylık tur. Fiyatın nedenini görmek için satırın üstüne gelin.
market-note-abroad = Arz, talep ve fiyatı oluşturanlar yalnız kendi pazarlarınızda bilinir.
col-good = Mal
col-price = Fiyat
col-supply = Arz
col-demand = Talep
region-alps = Alpler
region-balkans = Balkanlar
region-central_europe = Orta Avrupa
region-east = Doğu
region-france = Fransa
region-germany = Almanya
region-iberia = İberya
region-isles = Adalar
region-italy = İtalya
region-low_countries = Alçak Ülkeler
region-north = Kuzey

## Nüfus paneli
population-title = { $country }: { $people }
population-work = Çalışan: { $work } bin (nüfusa oranı { $share })
population-work-unknown = Çalışan: ?
col-province = Eyalet
col-people = Nüfus
col-at-work = İşte
col-class = Sınıf
col-needs = İhtiyaç
col-wealth = Altın
population-note = İhtiyaç: son üç aylık turda karşılanan pay.

## Bütçe paneli
budget-title = { $country }
budget-note = Vergi, pazar üç aylık turunu yaparken gelir. Harcama ve bakım her ay çıkar.
budget-lines-title = Gelir ve gider
col-this-month = Bu ay
col-last-month = Geçen ay
budget-line-opening = Açılış
budget-line-tax = Vergi
budget-line-upkeep = Bakım
budget-line-spending = Harcama
budget-line-construction = İnşaat
budget-line-event = Olaylar
col-item = Kalem
col-value = Değer
budget-treasury = Hazine
budget-tax-rate = Vergi oranı
budget-efficiency = Vergi verimi
budget-stability = İstikrar
budget-army = Ordu gücü
budget-war = Savaşta
budget-provinces = Eyalet sayısı

## Fiyat ipucu: bir fiyatın `explain --why` kalemleri
price-tooltip-title = { $good } fiyatı
price-tooltip-body = Şimdi { $value }; pazarın son turundan önce { $previous }.
price-tooltip-base = Taban fiyat: { $value }
price-tooltip-inactive = { $name }: etkin değil
price-stage-flat = Düz: taban artı düz kaynaklar = { $value }
price-stage-change = Değişimler: { $factor } ile çarpılır = { $value }
price-tooltip-change = { $name }: { $amount } (değişim)
price-tooltip-target = Hedef: { $value }
price-tooltip-share = Hedefe giden yolun payı: { $value }
price-tooltip-result = Fiyat: { $value }
price-tooltip-unknown = Başka pazardaki fiyatı neyin oluşturduğu haber olmaz: ?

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
rule-market_good-supply = Arz
rule-market_good-demand = Talep
rule-market_good-traded = Alınıp satılan
rule-market_good-good = Mal
rule-market_good-market = Pazar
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
invest-unknown_workplace = Böyle bir iş yeri yok
invest-unowned = Bu iş yerinin sahibi yok
invest-no_funds = Yatırımın bedeli { $cost }
invest-fully_grown = İş yeri daha fazla büyüyemez
invest-already_investing = Orada zaten bir yatırım sürüyor
invest-cooldown = Orada yeniden yatırım { $until } tarihinden sonra yapılabilir
invest-cannot_start = Yatırım başlatılamadı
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
