# Studi Kasus & Dokumentasi Portofolio ML — Ogi Resto (`6/`)

**Diperbarui: 10 Desember 2026.** Nomor baris merupakan snapshot kode lokal pada tanggal penulisan; cari nama fungsi jika baris bergeser. Dokumen ini tidak memastikan versi atau kondisi data yang sedang terpasang di produksi.

Dokumen ini disusun sebagai studi kasus teknis dan dokumentasi portofolio penerapan **Machine Learning tradisional** pada aplikasi katering produksi **Ogi Resto v6** (Next.js + Rust/Axum + Supabase PostgreSQL + Python ML). Seluruh angka eksperimen, batas evaluasi, dan lokasi implementasi kode disajikan secara jujur tanpa memasukkan data pribadi pelanggan (PII) maupun kredensial.

---


## Panduan membaca

- **Bab 1?2:** masalah bisnis, manfaat, dan perjalanan data dari transaksi hingga ditampilkan di aplikasi.
- **Bab 3?4:** sumber data, rumus algoritma, serta contoh hitungan manual.
- **Bab 5:** file, fungsi, dan nomor baris implementasi aktual.
- **Bab 6:** protokol evaluasi, arti metrik, contoh hitungan, dan hasil sintetis.
- **Bab 7?9:** event, pengujian, dan keterbatasan.
- **Bab 10?12:** artifacts, publikasi, panduan operasional lengkap, serta cara menjelaskan proyek.

Contoh hitungan manual berfungsi menjelaskan mekanisme, bukan hasil eksperimen produksi. Angka eksperimen sintetis dicantumkan terpisah di Bab 6.B.

## 1. Masalah Bisnis & Tujuan ML

Ogi Resto melayani pemesanan makan siang karyawan harian (_order hari ini_) serta _pre-order_ besok/tanggal tertentu dengan katalog menu yang berganti mengikuti jadwal hari (`Senin`–`Minggu`). Sebelum v6:

1. **Belum ada pemahaman pola perilaku pelanggan:** transaksi sebelumnya tidak terikat ke `customer_id` permanen, sehingga pengelola sulit membedakan pelanggan rutin, pelanggan bernilai tinggi, pelanggan baru, dan pelanggan yang mulai berkurang frekuensinya.
2. **Katalog statis tanpa personalisasi:** seluruh pelanggan melihat urutan menu yang sama walaupun pola makan harian tiap karyawan sangat khas dan berulang (_repeat consumption_).

### Dua Fitur ML Tradisional yang Dibangun

1. **Segmentasi Pelanggan (_Unsupervised Clustering_ — K-Means pada fitur RFM):** mengelompokkan pelanggan berdasarkan _Recency_, _Frequency_, dan _Monetary_ untuk membantu admin memahami retensi dan perilaku belanja di dashboard `/ogi` (label segmen internal **tidak** ditampilkan kepada pelanggan).
2. **Rekomendasi Menu Personal (_Implicit-Feedback Recommender_ — Item-Based Collaborative Filtering + pembanding Implicit ALS vs Popularity Baseline):** menampilkan bagian **"Rekomendasi untuk Anda"** pada halaman pelanggan yang hanya memuat menu makanan aktif sesuai jadwal hari pilihan, mengecualikan item non-makanan (_Alat Makan_), dan memiliki _fallback_ jujur bagi pelanggan baru (_cold-start_).

---

## 2. Arsitektur Sistem ML (Batch Python + Live Serving Rust)

```mermaid
flowchart TD
  DB[(Supabase PostgreSQL\norders, customers, menus\nekstraksi tanpa nama/email)] -->|Paginated Read + created_at cutoff| PY[6/ml Batch Pipeline Python]
  PY --> RFM[RFM Feature Engineering\n+ K-Means Silhouette Selection]
  PY --> REC[Popularity Baseline\nItem-Based CF Cosine\nImplicit ALS]
  RFM -->|Atomic RPC publish_ml_model_run| DB
  REC -->|Atomic RPC publish_ml_model_run| DB
  DB -->|Active Published Run\n+ Live Day Schedule & Price| RUST[6/backend Rust Axum]
  RUST -->|GET /api/recommendations\nGET /api/admin/ml/*| NEXT[6/frontend Next.js]
  NEXT -->|POST /api/recommendations/events\nimpression / click / add_to_cart| RUST
  DB -->|Trigger orders -> purchase_verified| DB
```

### Keputusan Arsitektur Utama

- **Batch Processing Python + Serving oleh Backend Rust:** model dilatih terjadwal (atau lewat alur review artefak lokal di PC) — **tidak pernah** dilatih setiap kali pelanggan membuka halaman. Backend Rust membaca hasil aktif dari PostgreSQL lalu menyaringnya secara _real-time_ terhadap **jadwal hari aktif dan harga operasional terbaru**. Pendekatan ini menghindari kebutuhan microservice API Python tambahan yang membebani RAM VPS.
- **Publikasi Atomik & Fallback Aman:** hasil training dipublikasikan lewat RPC `publish_ml_model_run` untuk mengaktifkan hasil lengkap per model. Publikasi RFM dan rekomendasi adalah dua proses terpisah; salah satunya dapat berhasil ketika yang lain gagal. Backend menyediakan **Popularity Baseline live** jika kandidat personal tidak tersedia; mekanisme ini bukan jaminan ketersediaan seluruh aplikasi.
- **Privasi Data (_Privacy-by-Design_):** `ogi_ml/data.py` hanya mengambil `id` (UUID pelanggan) dan `profile_completed` dari `customers` — **tidak pernah** mengambil nama lengkap, email, username, maupun divisi.

---


### Alur end-to-end satu siklus

```mermaid
flowchart TD
  A[Transaksi dengan customer_id] --> B[(Supabase operasional)]
  B --> C[PC: run_pipeline.py train]
  C --> D[Unit test dan ekstraksi]
  D --> E[RFM dan K-Means]
  D --> F[Evaluasi temporal tiga model rekomendasi]
  F --> G[Fit model pilihan pada seluruh dataset yang dimuat]
  E --> H[Artifacts lokal]
  G --> H
  H --> I[Operator meninjau laporan]
  I --> J[run_pipeline.py publish]
  J --> K[(Supabase: hasil ML aktif)]
  K --> L[Backend Rust: kandidat dan filter menu]
  L --> M[Pelanggan: rekomendasi]
  L --> N[Admin: segmen dan analitik]
  M --> A
```

1. Pesanan sah tercatat bersama identitas `customer_id` yang menghubungkannya ke pelanggan.
2. Perintah `train` menjalankan unit test; jika gagal, pengambilan data produksi belum dimulai.
3. Pipeline mengambil pelanggan, menu, dan transaksi dari Supabase dengan pagination.
4. RFM dihitung dan K-Means dicoba jika jumlah serta variasi pelanggan mencukupi.
5. Popularity, Item-CF, dan ALS dibandingkan menggunakan cutoff waktu yang sama. Transaksi test tidak dipakai untuk fit model evaluasi.
6. Model personal pilihan operator kemudian di-fit kembali pada seluruh transaksi yang dimuat untuk menghasilkan kandidat terbaru. Nilai evaluasi tetap berasal dari split sebelumnya.
7. Pipeline membuat rekomendasi pelanggan, daftar populer global, dan agregasi minat menu per segmen, lalu menyimpan artifacts.
8. Operator meninjau hasil dan menjalankan `publish` terpisah. Tidak ada promosi model otomatis berdasarkan skor tertinggi.
9. Backend membaca hasil aktif lalu menyesuaikannya dengan menu yang tersedia pada hari pilihan dan harga operasional terbaru.
10. Transaksi berikutnya menjadi input run berikutnya. Setiap pesanan baru tidak langsung memicu retraining.

| Komponen | Tanggung jawab |
| --- | --- |
| Next.js | Tampilan pelanggan/admin dan event interaksi |
| Rust di VPS | Identitas pelanggan, akses hasil, filter menu, fallback, analitik |
| Supabase | Transaksi, hasil model, metadata run, dan event |
| Python di PC | Ekstraksi, feature engineering, training, evaluasi, artifacts, publikasi |
| Operator | Memilih model, meninjau laporan, menentukan hasil yang diterbitkan |

Arsitektur ini merupakan **batch recommendation/precomputation**. Hasil perhitungan disimpan di Supabase; backend tidak memuat bobot estimator Python untuk menghitung ulang faktor ALS atau centroid K-Means pada setiap request.

## 3. Definisi Dataset & Feature Engineering

### A. Aturan Transaksi Valid (Zona Waktu `Asia/Jakarta`)

| Kategori Data                                                           | Perlakuan di Pipeline ML                     | Alasan Bisnis                                                                   |
| ----------------------------------------------------------------------- | -------------------------------------------- | ------------------------------------------------------------------------------- |
| `orders` dengan `customer_id IS NOT NULL` (`Cash` lunas & `Kasbon` sah) | **Disertakan**                               | Kasbon yang sah adalah transaksi riil karyawan dan tidak boleh dianggap gagal.  |
| `waiting_payments` belum dikonfirmasi & pesanan dibatalkan              | **Dikecualikan**                             | Pembayaran belum selesai sehingga bukan sinyal pembelian valid.                 |
| Transaksi historis lama (`customer_id IS NULL`)                         | **Dikecualikan dari profil personal**        | Tidak menggabungkan identitas pelanggan secara tebakan berbasis kemiripan nama. |
| Item kategori `Alat Makan` / `Perlengkapan` (misal Sendok)              | **Dikecualikan dari rekomendasi menu utama** | Tidak relevan direkomendasikan sebagai hidangan utama.                          |

### B. Rekayasa Fitur (_Feature Engineering_)

1. **Fitur RFM (`ogi_ml/rfm_segmentation.py`):**
   - **Recency ($R$):** jumlah hari sejak `order_date` valid terakhir hingga akhir jendela analisis (`ML_ANALYSIS_DAYS`, default `90` hari, WIB).
   - **Frequency ($F$):** jumlah **`order_number` unik** pada periode analisis (menghindari menghitung tiap baris item dalam 1 transaksi sebagai pesanan terpisah).
   - **Monetary ($M$):** total nilai `total_price` transaksi valid pada periode analisis.
   - **Pra-pemrosesan:**
     1. Pelanggan tanpa transaksi valid dipisahkan ke kelompok **`Belum Cukup Data`**.
     2. _Outlier_ dipangkas (_clipping_) pada persentil ke-99 ($p_{99}$).
     3. Transformasi $\log(1 + x)$ (`np.log1p`) untuk meredam distribusi miring (_right-skewed_).
     4. Standardisasi (`StandardScaler`) agar jarak Euclidean K-Means tidak didominasi satuan Rupiah pada $M$.
     5. Guard khusus: jika seluruh pelanggan aktif memiliki nilai fitur identik (variansi nol), pipeline mempertahankan status **`insufficient_data`** tanpa memaksakan cluster semu.
2. **Matriks Interaksi Pelanggan–Menu (`ogi_ml/recommender.py`):**
   - Bobot sinyal pembelian implisit:
     $$r_{ui} = \log(1 + \text{total\_qty}_{ui})$$
     Pembobotan logaritmik memastikan pengulangan pesanan memperkuat sinyal minat tanpa didominasi satu pesanan borongan ekstrem.

---


### C. Kontrak data dan batas implementasi

| Tabel | Kolom yang dipilih saat ekstraksi |
| --- | --- |
| `customers` | `id`, `profile_completed` |
| `menus` | `id`, `name`, `price`, `category`, `is_active` |
| `orders` | `order_number`, `customer_id`, `items`, `total_price`, `order_date`, `payment_method`, `created_at` |

`profile_completed` dimuat tetapi bukan fitur numerik model. UUID merupakan pengenal pseudonim yang dapat dihubungkan ke pelanggan; artifacts berisi ID tidak otomatis anonim. Kasbon sah yang masuk `orders` belum berarti utangnya sudah lunas. Kepastian transaksi sah bergantung pada alur operasional yang memasukkannya ke tabel tersebut.

Ekstraksi meminta halaman berurutan sampai kosong, menaikkan offset menurut jumlah baris aktual yang diterima, dan memakai cutoff `created_at <= snapshot`. Duplikat nomor pesanan membuat pipeline berhenti. Ini bukan snapshot database dengan isolasi penuh; perubahan/penghapusan baris saat ekstraksi masih dapat memengaruhi hasil.

**`--days` membatasi fitur RFM saja.** Rekomendasi dan evaluasi menggunakan seluruh transaksi yang dimuat dataset. Rentang RFM adalah `[tanggal acuan - analysis_days, tanggal acuan]`, dengan kedua batas inklusif; konfigurasi 90 berarti selisih batas 90 hari.

Untuk rekomendasi, item metadata dilewati dan kuantitas memakai `max(1, int(qty or 1))`. Kuantitas kosong/nol/negatif menjadi minimal satu; input yang tidak dapat dikonversi dapat menyebabkan error. Monetary RFM memakai `total_price` pesanan, bukan penjumlahan ulang harga item makanan saja.

## 4. Alasan Pemilihan Algoritma, Baseline, & Formula

| Model                                  | Peran                                    | Rumus / Mekanisme Inti & Alasan Pemilihan                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------------------- | ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **K-Means (RFM)**                      | Segmentasi Pelanggan                     | Ringan, transparan, dan mudah dijelaskan ke admin lewat rata-rata $R, F, M$ tiap centroid. Memilih $k \in [2..5]$ terbaik via **Silhouette Score** + pemeriksaan kestabilan ukuran cluster. **Nama segmen bisnis ditetapkan pasca-inspeksi centroid** berdasarkan skor komposit $(F, M, -R)$ sehingga tidak keliru saat nomor cluster bergeser setelah retraining.                                                                                                                                          |
| **Popularity Baseline**                | Tolok Ukur Wajib & _Cold-Start Fallback_ | Mengukur performa menu populer sebelum mengklaim model personal lebih baik, sekaligus menyediakan rekomendasi jujur (_"Populer Hari Ini"_) untuk pelanggan baru atau saat model kosong.                                                                                                                                                                                                                                                                                                                     |
| **Item-Based Collaborative Filtering** | Model Rekomendasi Utama                  | Sangat cocok untuk katalog katering berukuran menengah (~47 menu) dengan pola pembelian berulang. Kemiripan antar-menu dihitung dari pola pembelian bersama via **Cosine Similarity**: $\text{sim}(i, j) = \frac{\mathbf{r}_{\cdot i} \cdot \mathbf{r}_{\cdot j}}{\|\mathbf{r}_{\cdot i}\|_2 \|\mathbf{r}_{\cdot j}\|_2}$, dan skor kandidat $\hat{s}_{uj} = \sum_i r_{ui}\,\text{sim}(i, j) + \beta\,r_{uj}$ dengan **`repeat_boost` ($\beta = 0.35$)** karena makanan adalah pembelian berulang yang sah. |
| **Implicit ALS**                       | Model Pembanding                         | Faktorisasi matriks _implicit feedback_ Hu–Koren–Volinsky dengan kepercayaan $c_{ui} = 1 + \alpha r_{ui}$ dan regularisasi L2 ($\lambda$) untuk menangkap faktor laten saat matriks interaksi makin padat.                                                                                                                                                                                                                                                                                                  |

_(Catatan prinsipil: RFM bukan ukuran selera makanan, sehingga cluster RFM **tidak** dijadikan satu-satunya dasar rekomendasi menu; minat menu per segmen pada dashboard admin dihitung terpisah dari riwayat interaksi aktual tiap segmen.)_

---


### A. Contoh manual fitur RFM dan pra-pemrosesan

Untuk pelanggan `u` dan tanggal acuan `T`:

```text
R_u = selisih hari antara T dan tanggal transaksi terakhir dalam jendela
F_u = jumlah order_number unik dalam jendela
M_u = jumlah total_price pesanan unik dalam jendela
```

Dengan tanggal acuan 10 Desember 2026:

| Pesanan | Tanggal | Nilai |
| --- | --- | ---: |
| O-1 | 1 Desember | Rp20.000 |
| O-2 | 5 Desember | Rp30.000 |
| O-3 | 9 Desember | Rp25.000 |

Hasilnya `R=1`, `F=3`, `M=75.000`. Tiga item di dalam O-1 tetap dihitung sebagai satu pesanan. Pelanggan tanpa transaksi valid diberi status `insufficient_data`.

Pada setiap fitur R, F, dan M diterapkan:

```text
x_clip = clip(x, 0, max(p99_fitur, 1))
x_log  = ln(1 + x_clip)
z      = (x_log - rata_rata_fitur) / simpangan_baku_fitur
```

Jika clipping tidak mengubah contoh, hasil log adalah sekitar `[0,6931; 1,3863; 11,2253]`. P99, rata-rata, dan simpangan baku dihitung dari seluruh pelanggan aktif pada run, sehingga nilai z tidak dapat ditentukan hanya dari satu pelanggan. StandardScaler menggunakan varians populasi dan menangani fitur konstan agar tidak membagi nol.

### B. K-Means, pemilihan k, dan label bisnis

K-Means meminimalkan jumlah kuadrat jarak fitur pelanggan yang sudah distandardisasi ke centroid kelompoknya:

```text
J = jumlah_u ||z_u - mu_cluster(u)||?
```

Algoritma bergantian menempatkan titik ke centroid terdekat dan menghitung centroid baru sebagai rata-rata anggota. Contoh dua titik dalam ruang fitur standar `[0,0,0]` dan `[0,2,0]` memiliki centroid `[0,1,0]`. Masing-masing memberi kuadrat jarak 1, sehingga total kontribusi pada objective adalah 2.

Implementasi mencoba clustering jika minimal enam pelanggan memiliki transaksi. Kandidat k adalah `2 ... min(5, jumlah pelanggan aktif - 1, jumlah titik unik)`. Titik unik diperiksa setelah pembulatan enam desimal. Setiap kandidat menggunakan `KMeans(n_init=10, random_state=42)`.

Silhouette untuk satu titik:

```text
a = rata-rata jarak ke anggota lain dalam cluster yang sama
b = rata-rata jarak terkecil ke cluster lain
s = (b - a) / max(a, b)
```

Jika `a=1` dan `b=3`, silhouette adalah `0,6667`. Skor model merupakan rata-rata seluruh titik; ini ukuran pemisahan kelompok, bukan akurasi klasifikasi.

Jika dataset memiliki minimal 12 pelanggan dan sebuah cluster hanya beranggota satu, skor pemilihan kandidat dikurangi `0,15`. Kandidat dengan silhouette `0,60` yang terkena penalti mendapat skor pemilihan `0,45`, sehingga kandidat stabil dengan silhouette `0,55` dipilih. Metrik yang dilaporkan tetap silhouette asli. Pemeriksaan ukuran cluster ini bukan pengujian stabilitas lintas seed/waktu.

Setelah clustering, nama bisnis ditentukan dengan mengurutkan rata-rata RFM asli:

```text
skor_label = 2 ? avg_frequency + avg_monetary / 25000 - 0,12 ? avg_recency
```

Contoh `avg_F=10`, `avg_M=250.000`, `avg_R=2` menghasilkan `29,76`. Template nama mengikuti jumlah cluster terpilih. K-Means menemukan kelompok, sedangkan aturan ini memberi namanya. Label ?Berisiko Tidak Aktif? bukan probabilitas churn, dan nomor cluster dapat berubah saat retraining.

### C. Matriks interaksi dan baseline populer

Kuantitas menu dijumlahkan per pasangan pelanggan?menu lalu diubah menjadi `r_ui = ln(1 + total_qty_ui)`. Pembelian 1, 3, dan 9 porsi menghasilkan bobot `0,6931`, `1,3863`, dan `2,3026`. Log meredam pengaruh pembelian borongan; bobot bukan probabilitas menyukai menu.

Popularity Python menjumlahkan kuantitas mentah setiap menu dari transaksi training dan mengurutkannya menurun. Jika ayam dibeli 12 porsi dan ikan 8 porsi, ayam berada lebih atas. Tie dipecahkan dengan ID menu. Baseline berfungsi sebagai pembanding dan fallback bagi pelanggan tanpa histori.

### D. Item-Based CF: dari cosine menjadi skor rekomendasi

Cosine membandingkan kolom menu pada matriks pelanggan?menu. Diagonal similarity diset nol; penguatan menu yang pernah dibeli ditambahkan terpisah:

```text
sim(i,j) = dot(r_:i, r_:j) / (norm(r_:i) ? norm(r_:j))
score(u,j) = jumlah_i r_ui ? sim(i,j) + 0,35 ? r_uj
```

Contoh kuantitas sebelum log:

| Pelanggan | A | B | C |
| --- | ---: | ---: | ---: |
| U1 | 1 | 1 | 0 |
| U2 | 1 | 1 | 0 |
| U3 | 0 | 1 | 1 |

Setiap 1 menjadi `a=ln(2)=0,6931`. Faktor a saling menghilangkan pada rasio cosine:

```text
sim(A,B) = 2 / sqrt(2?3) = 0,8165
sim(B,C) = 1 / sqrt(3?1) = 0,5774
sim(A,C) = 0

Untuk U1:
score(A) = a?0,8165 + 0,35?a ? 0,8086
score(B) = a?0,8165 + 0,35?a ? 0,8086
score(C) = a?0,5774             ? 0,4002
```

A dan B memiliki skor sama; contoh tidak menjanjikan urutan tie tertentu. C memperoleh skor meskipun belum dibeli U1 karena hubungannya dengan B. Kode mengurutkan skor menurun, melewati skor tidak positif, dan menambah fallback jika kandidat kurang.

Menu favorit tetap boleh muncul karena makanan merupakan pembelian berulang. `repeat_boost` hanya digunakan Item-CF, bukan ALS. Kemiripan berasal dari interaksi pelanggan, bukan analisis rasa, bahan, foto, atau kandungan gizi. Teks alasan rekomendasi adalah interpretasi aturan, bukan penjelasan kausal.

### E. Implicit ALS: preference, confidence, dan pembaruan faktor

```text
p_ui = 1 jika r_ui > 0, selain itu 0
c_ui = 1 + alpha ? r_ui
prediksi_ui = dot(x_u, y_i)

Loss = jumlah_(u,i) c_ui ? (p_ui - dot(x_u,y_i))?
       + lambda ? (jumlah_u ||x_u||? + jumlah_i ||y_i||?)
```

`p` menyatakan interaksi pembelian, `c` tingkat kepercayaan. Tidak membeli bukan bukti tidak suka; pasangan tersebut tetap memiliki target nol dengan bobot dasar satu. X dan Y adalah faktor laten pelanggan dan menu.

Default: `factors=8`, `alpha=15`, `reg=0.15`, `iterations=12`, `seed=42`. Faktor aktual adalah `min(8, jumlah pelanggan - 1, jumlah menu - 1)`. Jika pelanggan atau menu yang berinteraksi kurang dari tiga, model memakai fallback populer.

ALS memperbarui faktor pelanggan ketika faktor menu tetap, lalu sebaliknya. Persamaan pembaruan pelanggan pada kode:

```text
A_u = Y?Y + Y?(C_u - I)Y + lambda?I
b_u = Y?C_u p_u
x_u = solve(A_u, b_u)
```

Implementasi memakai `np.linalg.solve`, bukan inverse eksplisit. Pembaruan item memakai bentuk simetris terhadap X.

Ilustrasi satu dimensi untuk memahami persamaan, bukan dataset minimum yang dapat melatih implementasi: `r=ln(2)`, `c?11,3972`, faktor menu tetap `y=0,5`, dan `lambda=0,15` memberikan:

```text
x = (c?0,5?1) / (c?0,5? + 0,15) ? 1,9000
skor = x?0,5 ? 0,9500
```

Pada training sebenarnya, pembaruan melibatkan seluruh menu/pelanggan dan diulang. Skor bukan probabilitas dan tidak harus berada pada rentang 0?1. Faktor laten tidak otomatis dapat diberi arti ?suka pedas? atau atribut bahan makanan tertentu.

### F. Agregasi minat menu per segmen

`compute_segment_menu_affinity` menggabungkan segmen dengan histori pembelian lalu menghitung:

```text
share_pct(menu, segmen) = 100 ? total_qty_menu / total_qty_semua_menu_segmen
```

Jika segmen membeli 20 porsi A dan 30 porsi B, share A adalah 40%. Default menyimpan lima menu teratas; penyebut tetap seluruh menu makanan valid segmen, sehingga share top-5 tidak harus berjumlah 100%.

Ini agregasi deskriptif, bukan algoritma ML tambahan. Field `order_count` bertambah per kemunculan baris item; jika satu menu muncul dua kali sebagai baris berbeda pada pesanan yang sama, penghitung tersebut bukan jumlah nomor pesanan unik. Rekomendasi personal tetap memakai interaksi pelanggan, bukan hanya segmen RFM.

## 5. Peta Implementasi Algoritma di Kode Aktual (`6/`)

Semua path berikut relatif terhadap folder `6/`. Rentang Python mengikuti definisi fungsi/kelas aktual; baris Rust/SQL/JS menunjuk awal blok terkait. Nama fungsi tetap menjadi pegangan jika nomor baris bergeser. Klik tautan file lalu gunakan Go to Line pada editor.

| Tahap | File | Fungsi / kelas / penanda | Baris |
| --- | --- | --- | --- |
| Pagination REST | [ml/ogi_ml/data.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/data.py) | `get` | 87?106 |
| Dataset dan cutoff | [ml/ogi_ml/data.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/data.py) | `load_supabase_dataset` | 152?178 |
| Filter makanan | [ml/ogi_ml/data.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/data.py) | `is_food_menu` | 56?60 |
| Fitur RFM | [ml/ogi_ml/rfm_segmentation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/rfm_segmentation.py) | `compute_rfm_features` | 15?81 |
| Formula label bisnis | [ml/ogi_ml/rfm_segmentation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/rfm_segmentation.py) | `_assign_business_labels` | 84?123 |
| Clipping, scaling, K-Means, silhouette | [ml/ogi_ml/rfm_segmentation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/rfm_segmentation.py) | `train_rfm_kmeans` | 126?328 |
| Matriks log-kuantitas | [ml/ogi_ml/recommender.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/recommender.py) | `build_interaction_matrix` | 13?53 |
| Baseline Python | [ml/ogi_ml/recommender.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/recommender.py) | `PopularityBaseline` | 56?88 |
| Cosine dan repeat boost | [ml/ogi_ml/recommender.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/recommender.py) | `ItemBasedCFRecommender` | 91?165 |
| Confidence dan solve ALS | [ml/ogi_ml/recommender.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/recommender.py) | `ImplicitALSRecommender` | 168?269 |
| Agregasi minat per segmen | [ml/ogi_ml/recommender.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/recommender.py) | `compute_segment_menu_affinity` | 272?321 |
| Temporal split | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `split_orders_by_cutoff` | 18?33 |
| Himpunan menu test | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `_ground_truth_by_customer` | 36?52 |
| Rumus NDCG dan duplikat | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `ndcg_at_k` | 55?68 |
| Agregasi metrik | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `_evaluate_recommender` | 87?125 |
| Kesamaan himpunan dan urutan | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `compare_top_k` | 71?84 |
| Evaluasi tiga model | [ml/ogi_ml/evaluation.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/evaluation.py) | `evaluate_temporal_models` | 128?190 |
| Orkestrasi dan fit hasil akhir | [ml/ogi_ml/pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/pipeline.py) | `run_offline_pipeline` | 23?72 |
| Penulisan tabel dan RPC | [ml/ogi_ml/pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/pipeline.py) | `publish_to_supabase` | 75?161 |
| Simpan artifacts | [ml/train/run_pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/train/run_pipeline.py) | `save_artifact` | 83?103 |
| Verifikasi checksum/struktur | [ml/train/run_pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/train/run_pipeline.py) | `load_artifact` | 106?124 |
| Project, lock, receipt | [ml/train/run_pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/train/run_pipeline.py) | `publish_artifact` | 127?149 |
| CLI dan urutan train/publish | [ml/train/run_pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/train/run_pipeline.py) | `main` | 152?206 |
| Generator eksperimen | [ml/ogi_ml/synthetic.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/ogi_ml/synthetic.py) | `generate_synthetic_dataset` | 47?122 |
| Pengujian ranking dan kompatibilitas | [ml/tests/test_evaluation_ranking.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/tests/test_evaluation_ranking.py) | `RankingEvaluationTests` | 13?93 |
| Skema run dan metrics JSONB | [backend/migrations/011_ml_pipeline_tables.sql](../../migrations/011_ml_pipeline_tables.sql) | `CREATE TABLE IF NOT EXISTS public.ml_model_runs` | 7 (awal blok) |
| Aktivasi atomik per model_type | [backend/migrations/011_ml_pipeline_tables.sql](../../migrations/011_ml_pipeline_tables.sql) | `CREATE OR REPLACE FUNCTION public.publish_ml_model_run` | 126 (awal blok) |
| Purchase terverifikasi | [backend/migrations/013_customer_security_and_attribution.sql](../../migrations/013_customer_security_and_attribution.sql) | `CREATE OR REPLACE FUNCTION public.emit_order_purchase_events` | 68 (awal blok) |
| Verifikasi atribusi | [backend/migrations/013_customer_security_and_attribution.sql](../../migrations/013_customer_security_and_attribution.sql) | `CREATE OR REPLACE FUNCTION public.register_order_attribution` | 84 (awal blok) |
| Pilih run aktif dan kandidat pelanggan | [backend/src/db.rs](../../src/db.rs) | `pub async fn get_recommendations_for_customer` | 3404 (awal blok) |
| Fallback live | [backend/src/ml_store.rs](../../src/ml_store.rs) | `pub fn build_popular_fallback_recommendations` | 111 (awal blok) |
| Filter menu dan harga live | [backend/src/ml_store.rs](../../src/ml_store.rs) | `pub fn filter_and_hydrate_ml_recommendations` | 234 (awal blok) |
| Endpoint rekomendasi | [backend/src/server.rs](../../src/server.rs) | `async fn recommendations_handler` | 1287 (awal blok) |
| Analitik admin | [backend/src/db.rs](../../src/db.rs) | `pub async fn get_admin_ml_recommendations` | 3714 (awal blok) |
| Antarmuka pelanggan | [frontend/app/views/RecommendationsSectionView.js](https://github.com/jamaljml18/ogi-resto-fe-2/blob/main/app/views/RecommendationsSectionView.js) | `export default function RecommendationsSectionView` | 16 (awal blok) |
| Dashboard admin | [frontend/app/views/admin/AdminMlInsightsView.js](https://github.com/jamaljml18/ogi-resto-fe-2/blob/main/app/views/admin/AdminMlInsightsView.js) | `export default function AdminMlInsightsView` | 29 (awal blok) |

---

## 6. Metode Pembagian Data & Hasil Evaluasi Aktual

### A. Metode Evaluasi Anti Kebocoran Masa Depan (_Temporal Split_)

- Transaksi dipisahkan berdasarkan waktu (`cutoff_date`): seluruh interaksi **sebelum** `cutoff_date` dipakai untuk membentuk model, sedangkan transaksi **pada/setelah** `cutoff_date` menjadi _ground truth_ pengujian.
- Parameter evaluasi `--k` (default `5`) dipisahkan secara eksplisit dari `--top-k` / `ML_TOP_K` (default `6`, jumlah kandidat yang disimpan untuk produksi).


### Contoh hitungan metrik dan rincian protokol

Cutoff default diambil dari kuantil sekitar 80% daftar tanggal transaksi. Karena transaksi pada tanggal sama masuk sisi split yang sama, proporsi akhir tidak harus tepat 80:20. Semua model memakai cutoff, katalog, pelanggan uji, dan K yang sama.

Ground truth merupakan himpunan menu makanan aktif yang dibeli pelanggan pada periode test; pembelian menu yang sama berulang tidak memperbesar jumlah item relevan. Pelanggan tanpa ground truth makanan valid tidak masuk rata-rata. Pelanggan test yang baru dapat menerima fallback; metrik belum dipisahkan per cohort cold-start/pelanggan lama.

```text
hits_u      = jumlah menu unik dalam (top-K_u ? ground_truth_u)
Recall_u    = hits_u / jumlah ground_truth_u
Precision_u = hits_u / max(1, min(K, jumlah prediksi_u))
Coverage    = jumlah menu unik direkomendasikan / ukuran katalog valid
DCG_u       = jumlah posisi_i [rel_i / log2(i+1)]
IDCG_u      = jumlah posisi_i=1..min(K, jumlah ground_truth_u) [1/log2(i+1)]
NDCG_u      = DCG_u / IDCG_u
```

Recall, Precision, dan NDCG memakai rata-rata per pelanggan (macro average), lalu dibulatkan empat desimal. Prediksi kosong bernilai nol; duplikat tetap menempati posisi tetapi hanya kemunculan pertama memperoleh kredit NDCG.

Contoh manual dengan `ground truth={A,B}` dan `K=5`:

| Prediksi | Recall | Precision | DCG | NDCG |
| --- | ---: | ---: | ---: | ---: |
| A, B, C, D, E | 1 | 0,4 | 1 + 1/log2(3) = 1,6309 | 1 |
| C, D, E, A, B | 1 | 0,4 | 1/log2(5) + 1/log2(6) = 0,8175 | 0,5013 |

Kedua daftar menemukan A dan B, tetapi NDCG menghargai penempatan lebih awal. Jika katalog berisi 10 menu dan gabungan rekomendasi semua pelanggan memuat 6 menu unik, Coverage=0,6. Coverage tinggi belum tentu berarti rekomendasi relevan.

Pembagian waktu menghindari pemakaian transaksi test saat fit model evaluasi. Namun katalog memakai status aktif saat ekstraksi; evaluasi belum menyimulasikan seluruh kondisi historis ketersediaan menu.

### B. Hasil Evaluasi Reproduksibel pada Dataset Sintetis Terisolasi

> **Catatan Kejujuran Eksperimen:** Hasil di bawah berasal dari **dataset sintetis deterministik terisolasi (`is_synthetic: true`, `seed = 42`, 40 pelanggan, 292 transaksi)** khusus untuk verifikasi & reproduksi eksperimen offline. Angka ini **bukan** klaim performa pada pelanggan produksi dan **bukan** bukti peningkatan penjualan.

#### 1. Segmentasi K-Means RFM (`seed = 42`, jendela 90 hari)

- **Cluster terpilih:** `k = 3` dengan **Silhouette Score = `0.5700`** (tidak mengklaim akurasi klasifikasi karena clustering tidak berlabel).
- **Karakteristik Segmen:**
  - _Pelanggan Setia & Bernilai Tinggi_ (10 pelanggan): Avg Recency `4,1` hr · Avg Frequency `16,2x` · Avg Monetary `Rp 325.700`
  - _Pelanggan Rutin_ (15 pelanggan): Avg Recency `17,4` hr · Avg Frequency `7,2x` · Avg Monetary `Rp 92.667`
  - _Pelanggan Sesekali / Perlu Perhatian_ (11 pelanggan): Avg Recency `48,8` hr · Avg Frequency `2,0x` · Avg Monetary `Rp 27.273`
  - _Belum Cukup Data_ (4 pelanggan baru tanpa transaksi valid)

#### 2. Perbandingan Model Rekomendasi Temporal (`cutoff_date = 2026-11-21`, 228 train / 64 test, `K = 5`)

| Model | Pelanggan Uji | Recall@5 | Precision@5 | Coverage@5 | NDCG@5 |
| --- | --- | --- | --- | --- | --- |
| **Popularity Baseline** | 22 | `0.4318` | `0.3273` | `0.2941` | `0.4493` |
| **Item-Based CF (Cosine)** | 22 | `1.0000` | `0.7455` | `0.9412` | `0.9859` |
| **Implicit ALS (`implicit_als`)** | 22 | `1.0000` | `0.7455` | `0.9412` | `0.9806` |

Evaluasi sintetis ini mencakup 22 pelanggan uji dengan paket selera tetap berisi empat menu, sementara evaluasi meminta lima rekomendasi; kondisi tersebut membuat Recall@5 sempurna lebih mudah dicapai. Kesamaan metrik agregat tidak berarti prediksi identik: himpunan top-5 sama pada 9 dari 22 pelanggan, tetapi urutan top-5 tidak sama untuk satu pun pelanggan uji.

Seed tetap mendukung reproduksibilitas; keterbatasannya terletak pada pola data yang sederhana dan stabil. Hasil ini merupakan sanity check pipeline, bukan bukti performa produksi, kesetaraan algoritma, atau signifikansi keunggulan model. `repeat_boost` hanya digunakan Item-Based CF, bukan ALS; pengaruhnya belum diukur melalui eksperimen ablasi.

NDCG@5 membedakan kualitas urutan pada eksperimen ini: Item-CF `0.9859` dan ALS `0.9806`. Selisih tersebut belum membuktikan keunggulan pada data nyata.

- **Recall@K:** proporsi menu relevan periode test yang tercakup dalam top-K, dirata-ratakan per pelanggan.
- **Precision@K:** jumlah menu relevan unik yang direkomendasikan dibagi jumlah prediksi yang dikembalikan (maksimal K), lalu dirata-ratakan per pelanggan. Jika model mengembalikan kurang dari K item, penyebut mengikuti jumlah tersebut; prediksi kosong bernilai nol.
- **Coverage@K:** jumlah menu unik yang direkomendasikan kepada seluruh pelanggan uji dibagi ukuran katalog makanan aktif.
- **NDCG@K:** kualitas urutan dengan relevansi biner dari pembelian periode test. DCG menjumlahkan `rel_i / log2(i + 1)` untuk posisi mulai 1; IDCG menempatkan `min(K, jumlah menu relevan)` menu relevan di urutan teratas. Nilai pelanggan dirata-ratakan lalu dibulatkan empat desimal. Menu duplikat tetap menempati posisi aslinya dan hanya kemunculan pertama yang memperoleh kredit. Prediksi kosong bernilai nol; pelanggan tanpa ground truth relevan dikecualikan dari seluruh rata-rata per pelanggan.

Ground truth berasal dari pembelian dalam periode test, bukan label klik atau bukti kausal. NDCG tidak membuktikan peningkatan klik atau penjualan. Evaluasi juga menggunakan status aktif menu saat ini, karena histori ketersediaan harian belum tersimpan.

Output `evaluation.top_k_comparison.item_cf_vs_implicit_als` menyimpan `evaluated_customers`, `identical_sets`, dan `identical_rankings` pada pelanggan, cutoff, katalog, dan K yang sama, tanpa mencantumkan ID pelanggan.

#### 3. Catatan Historis Produksi (Bukan Verifikasi Kondisi Saat Ini)

Pada eksekusi awal terhadap database Supabase produksi (sebelum transaksi ber-`customer_id` terakumulasi cukup banyak), pipeline secara jujur melaporkan `rfm_status: "insufficient_data"` dan mempublikasikan status tersebut. Implementasi menyediakan **fallback Populer Hari Ini** di sisi pelanggan dan penanda _Belum Cukup Data_ di dashboard admin `/ogi`.

---

## 7. Pencatatan Event & Atribusi Pembelian Terverifikasi (Migrasi `013`)

Untuk mengukur dampak nyata (bukan hanya metrik offline), sistem merekam funnel interaksi pada `ml_recommendation_events`:

- **Dari Browser (ter-deduplikasi `event_id` agar aman dari re-render React):** `impression`, `click`, dan `add_to_cart`. Event `purchase` yang dikirim langsung dari browser **ditolak** server.
- **Dari Server & Trigger Database (`purchase_verified = true`):** atribusi dicatat pada `ml_order_attributions` setelah memverifikasi kecocokan `request_id`, `menu_id`, dan pemilik `customer_id`. Trigger `AFTER INSERT` pada `orders` menerbitkan tepat **1 event per pasangan `order–menu`** ketika pesanan `Kasbon` sah tercatat atau pesanan `Cash` benar-benar dilunasi lewat admin/Baileys (pesanan _waiting_ atau dibatalkan tidak dihitung).
- **Dashboard Admin (`/ogi` → Tab Analitik ML):** menampilkan kartu KPI funnel (**Tayangan**, **Klik + CTR**, **Tambah Keranjang + ATC**, **Pembelian Terverifikasi + Konversi**), tabel perbandingan model offline, menu paling sering direkomendasikan, minat menu per segmen, dan ringkasan segmen RFM secara responsif di desktop maupun HP.

---

## 8. Cara Mereproduksi Eksperimen & Menjalankan Pengujian

```powershell
cd E:\Antigravity\Catering\6\ml

# 1. Jalankan 30 unit test ML (RFM, anti future-leakage, cold-start, eksklusi Alat Makan, repeat purchase)
python -B -m unittest discover -s tests -v

# 2. Reproduksi evaluasi temporal & RFM pada dataset sintetis aman (tidak menulis ke Supabase)
python -B -m ogi_ml.pipeline evaluate --source synthetic --k 5

# 3. Alur training + tinjau artefak lokal sebelum publikasi ke Supabase nyata
.\train\train.ps1
.\train\publish.ps1 -Artifact '.\train\artifacts\<RUN_ID>\artifact.json'
```

---

## 9. Batasan Model & Rencana Pengembangan

### Batasan yang Diakui Secara Jujur

1. **Histori ketersediaan menu:** database menyimpan jadwal mingguan aktif saat ini, belum menyimpan log snapshot perubahan stok/jadwal masa lalu; oleh karena itu evaluasi offline menyaring berdasarkan status `is_active` saat evaluasi dijalankan.
2. **Makna sinyal implisit:** belum pernah membeli suatu menu tidak berarti pelanggan tidak menyukainya, dan pola pembelian tidak pernah dipakai untuk mengklaim preferensi alergi, halal, atau kesehatan.
3. **Klaim dampak bisnis:** metrik offline yang tinggi pada data sintetis bukan bukti peningkatan penjualan nyata; funnel `purchase_verified` membantu pemantauan, tetapi pembuktian sebab-akibat membutuhkan rancangan eksperimen seperti A/B test.
4. **Snapshot ekstraksi:** ekstraksi Supabase menggunakan paginasi stabil ber-cutoff `created_at` (bukan snapshot isolasi _repeatable read_ penuh), sehingga training produksi disarankan dijalankan pada jam sepi transaksi (misal pukul `02:00 WIB`).

### Rencana Pengembangan Selanjutnya

- Menyimpan _snapshot_ jadwal dan ketersediaan menu harian historis untuk evaluasi offline yang lebih akurat terhadap dinamika menu harian.
- Menerapkan _time-decay_ pada bobot interaksi agar selera musiman lebih cepat beradaptasi.
- Menambahkan eksperimen _online A/B testing_ (Popularity Baseline vs Item-Based CF vs Implicit ALS) menggunakan data funnel `purchase_verified` nyata di produksi.
- Menambahkan skrip retensi otomatis untuk mengarsipkan `ml_model_runs` lama yang tidak aktif.


## 10. Artifacts, Publikasi, dan Penyajian Hasil

### A. Apa yang dihasilkan training?

| File | Isi dan tujuan |
| --- | --- |
| `artifact.json` | Envelope versi skema, sumber, project asal, laporan, dan snapshot hasil yang akan dipublikasikan |
| `report.json` | Jumlah data, konfigurasi, status/ringkasan RFM, evaluasi dan diagnostik |
| `manifest.json` | SHA-256 artifact untuk mendeteksi perubahan isi |
| `published.json` | Dibuat setelah publikasi berhasil; mencatat ID run, waktu, project, dan checksum |

Folder run menggunakan timestamp UTC dan sufiks acak. Artifacts tidak menyalin seluruh dataset pesanan mentah, tetapi hasilnya tetap memuat ID pelanggan. Checksum merupakan pemeriksaan integritas, bukan tanda tangan keamanan atau otorisasi.

Artifacts bukan file estimator `.pkl`: centroid, similarity matrix lengkap, dan faktor ALS tidak disimpan untuk inference di VPS. Hasil segmentasi dan rekomendasi telah dihitung di PC. Artifacts lama tanpa NDCG tetap kompatibel; untuk memperoleh metrik baru, buat run baru.

### B. Dari artifact menjadi hasil aktif di Supabase

`publish_artifact` memeriksa checksum, struktur, sumber data nyata, kesesuaian project, dan receipt publikasi lokal sebelumnya. Lock lokal mencegah dua publikasi artifact yang sama bersamaan. Publish tidak mengambil ulang data atau melakukan retraining.

| Tabel | Hasil yang disimpan |
| --- | --- |
| `ml_model_runs` | Model type, versi, status, metrics JSONB, konfigurasi, waktu publikasi |
| `ml_customer_segments` | Nilai RFM dan segmen setiap pelanggan |
| `ml_segment_summaries` | Rata-rata dan jumlah pelanggan per segmen |
| `ml_menu_recommendations` | Kandidat menu, rank, skor, sumber, dan alasan |
| `ml_segment_menu_affinity` | Agregasi pembelian menu per segmen |

Pipeline membuat run berstatus `running`, menulis hasil, kemudian memanggil `publish_ml_model_run`. RPC menonaktifkan versi lama **dengan model_type yang sama** dan mengaktifkan run baru dalam satu transaksi. Publikasi RFM dan rekomendasi tetap terpisah; jika publikasi kedua gagal, hasil pertama mungkin sudah aktif.

Backend memilih run aktif terbaru menurut `published_at` di antara `item_cf` dan `implicit_als`. Kedua model_type dapat memiliki run aktif masing-masing, tetapi serving memakai yang paling baru diterbitkan. Ini bukan pemilihan otomatis berdasarkan skor evaluasi tertinggi.

Jika database sudah berhasil diperbarui tetapi PC gagal menyimpan receipt, tidak adanya `published.json` tidak membuktikan publikasi belum terjadi. Periksa run/version sebelum mencoba ulang.

### C. Apa yang terjadi saat pelanggan membuka menu?

1. Endpoint menentukan pelanggan dan hari pilihan.
2. Backend membaca menu hari tersebut serta run rekomendasi aktif.
3. Kandidat pelanggan dibaca menurut rank dan dicocokkan dengan menu yang tersedia.
4. Nama, kategori, dan harga diambil dari data operasional terbaru; harga snapshot bukan penentu harga checkout.
5. Kandidat yang kurang diisi dengan fallback populer. Fallback Rust memiliki aturan pengenalan menu baru; perilakunya tidak sepenuhnya identik dengan baseline Python offline.
6. Frontend menampilkan kandidat dan merekam interaksi.

Admin menggunakan ringkasan segmen, minat menu, dan metrik melalui endpoint admin. NDCG tersedia pada JSON hasil dan artifacts; tampilan khusus NDCG belum ditambahkan pada dashboard saat dokumentasi ini dibuat.

Publikasi hasil ML saja tidak memerlukan SCP, build Rust, atau restart VPS. PC training dapat dimatikan setelah publikasi. Bot WhatsApp yang dijalankan di PC memiliki kebutuhan operasional tersendiri.

## 11. Panduan Operasional dari Awal sampai Selesai

### A. Persiapan sekali

```powershell
cd E:\Antigravity\Catering\6\ml
.\train\setup.ps1
.\.venv\Scripts\Activate.ps1
```

Siapkan `6/ml/.env` dengan `SUPABASE_URL` dan `SUPABASE_KEY` service_role project tujuan. Jangan meletakkan key tersebut di frontend. Pastikan migrasi yang diperlukan sudah tersedia: `011` menyediakan tabel pipeline, sedangkan `013` menambahkan atribusi purchase terverifikasi. Ikuti urutan migrasi aplikasi yang belum diterapkan, bukan menjalankan seluruh migrasi tanpa pemeriksaan.

### B. Uji alur menggunakan data sintetis

```powershell
python -B -m unittest discover -s tests -v
python -B train/run_pipeline.py evaluate --source synthetic --k 5
```

Evaluate juga membuat artifacts lokal, tetapi tidak otomatis menjalankan unit test seperti perintah train. Hasil sintetis ditolak untuk publikasi.

### C. Training data nyata

```powershell
python -B train/run_pipeline.py train --source supabase --model item_cf
```

| Opsi | Default | Makna |
| --- | --- | --- |
| `--model` | `item_cf` | Model personal hasil akhir; alternatif `implicit_als` |
| `--days` | 90 atau `ML_ANALYSIS_DAYS` | Rentang fitur RFM |
| `--k` | 5 | Banyak rekomendasi dalam evaluasi |
| `--top-k` | 6 atau `ML_TOP_K` | Maksimal kandidat tersimpan per pelanggan |

Jumlah cluster K-Means bukan `--k`: jumlah cluster dipilih terpisah. Argumen eksplisit mengalahkan environment. Ketiga pendekatan rekomendasi tetap dievaluasi walaupun satu model personal dipilih untuk hasil akhir.

### D. Tinjau dan publish

Buka `report.json` dari folder run yang ditampilkan terminal. Periksa sumber, jumlah data, status RFM, rentang waktu, konfigurasi, serta metrik. Status `insufficient_data` tidak boleh diklaim sebagai clustering yang berhasil. Belum ada gate otomatis yang menyatakan suatu run layak produksi hanya berdasarkan ambang metrik.

Ganti `RUN_YANG_DIPILIH` dengan folder run yang sudah ditinjau:

```powershell
python -B train/run_pipeline.py publish --artifact "train/artifacts/RUN_YANG_DIPILIH/artifact.json"
```

Periksa pesan berhasil dan `published.json`. Muat ulang aplikasi/admin lalu cocokkan versi atau run yang tersedia dengan receipt. Untuk pembaruan berikutnya, lakukan training baru dan publish artifact baru. Jangan mengedit artifact/manifest untuk memaksa publikasi.

Panduan tambahan: [README ML](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/README.md) dan [README training](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/train/README.md).

### E. Pengujian yang mendukung alur ini

Pada perubahan evaluasi terakhir, **30 unit test ML lulus**. Pembaruan dokumentasi ini memeriksa referensi serta contoh manual dan tidak mengakses Supabase produksi.

| Berkas | Perilaku yang diperiksa |
| --- | --- |
| [test_ml_pipeline.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/tests/test_ml_pipeline.py) | RFM, data sedikit, pelanggan baru, filter makanan, temporal split, pipeline sintetis |
| [test_regressions.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/tests/test_regressions.py) | Pagination, kegagalan halaman, duplikat, konfigurasi, fitur identik, penolakan sintetis |
| [test_training_workflow.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/tests/test_training_workflow.py) | Checksum, project, lock, artifacts, dan publikasi snapshot yang sama |
| [test_evaluation_ranking.py](https://github.com/jamaljml18/ogi-resto-ml-2/blob/main/tests/test_evaluation_ranking.py) | NDCG ideal/kosong/duplikat, K dinamis, diagnostik, artifacts, publikasi tiruan |

Pengujian publikasi menggunakan client tiruan. Tes memverifikasi kontrak kode, bukan status atau izin database produksi.

## 12. Manfaat, Batas Klaim, dan Penjelasan Portofolio

### A. Keuntungan yang dituju

| Pihak | Manfaat |
| --- | --- |
| Pelanggan | Kandidat menu sesuai histori dan kemudahan memesan ulang favorit |
| Admin | Ringkasan pelanggan rutin/bernilai tinggi/sesekali dan minat menu per segmen |
| Operasional | Training di PC dan serving melalui backend yang sudah tersedia |
| Pengembang | Alur dapat dijalankan ulang, hasil dapat ditinjau, dan versi publikasi tercatat |
| Portofolio ML | Bukti integrasi data, fitur, algoritma, evaluasi, artifacts, publikasi, serving, dan event |

### B. Batas penting tambahan

- **Staleness:** transaksi setelah training belum memengaruhi kandidat personal sampai run berikutnya. Filter ketersediaan menu tetap berjalan saat request.
- **Evaluasi:** belum ada rolling-window evaluation, interval ketidakpastian, atau laporan per cohort. Selisih NDCG kecil pada 22 pelanggan belum membuktikan keunggulan umum.
- **Skala:** matriks interaksi dan similarity berupa array dense. Similarity item memerlukan ruang kuadratik terhadap jumlah menu; ALS melakukan solve per pelanggan/item. Pertumbuhan dataset perlu pengukuran waktu dan RAM.
- **Repeat boost:** kontribusinya belum diukur melalui ablation test.
- **Event:** training saat ini memakai `orders`; klik belum menjadi fitur recommender. Tidak ada continuous learning dari setiap event.
- **Atribusi:** purchase rekomendasi memerlukan atribusi valid. Tidak semua pesanan otomatis menjadi purchase event rekomendasi. Rasio dashboard berbasis event, bukan otomatis konversi pengguna unik.
- **Operasional:** belum ada promosi model otomatis, retraining terjadwal otomatis bawaan, retensi run otomatis, atau transaksi gabungan RFM+rekomendasi.

### C. Contoh penjelasan singkat saat wawancara

> Saya membangun pipeline batch ML untuk aplikasi katering. Transaksi diolah menjadi fitur RFM untuk segmentasi K-Means dan matriks interaksi untuk rekomendasi Item-Based CF, dengan Popularity baseline dan Implicit ALS sebagai pembanding. Evaluasi memakai temporal split, Recall, Precision, Coverage, dan NDCG. Operator meninjau artifacts sebelum publikasi hasil ke Supabase, kemudian backend Rust menyajikan rekomendasi sesuai ketersediaan menu. Hasil sintetis digunakan untuk memeriksa alur dan reproduksibilitas; performa serta dampak bisnis pada data nyata perlu diukur terpisah.

Gunakan peta implementasi Bab 5 untuk menunjukkan kode yang mendukung setiap klaim. Manfaat bisnis pada Bab 1 dan Bab 12.A adalah tujuan penggunaan; pembuktiannya membutuhkan data dan eksperimen operasional.
