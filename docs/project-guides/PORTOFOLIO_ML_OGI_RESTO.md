# Studi Kasus & Dokumentasi Portofolio ML — Ogi Resto (`6/`)

## 1. Masalah Bisnis
Ogi Resto melayani pemesanan makan siang karyawan harian dan pre-order. Sebelumnya:
1. Pemesanan tidak terikat ke identitas pelanggan yang stabil (`customer_id`), sehingga pelanggan mengetik ulang nama/divisi di setiap transaksi dan admin kesulitan membaca pola retensi pelanggan.
2. Semua pelanggan melihat daftar menu yang sama tanpa personalisasi, sementara menu harian berubah sesuai jadwal hari (`Senin`–`Minggu`).

**Tujuan ML Tradisional:**
- **Segmentasi Pelanggan (K-Means RFM):** membantu admin memetakan kelompok pelanggan aktif, rutin, sesekali, hingga berisiko tidak aktif untuk evaluasi layanan.
- **Rekomendasi Menu Personal (Item-Based Collaborative Filtering + pembanding Implicit ALS):** membantu pelanggan menemukan menu makanan yang relevan sesuai kebiasaan pesanan tanpa memfilter pembelian ulang makanan favorit dan tanpa merekomendasikan item non-makanan (*Alat Makan*).

---

## 2. Arsitektur Sistem ML

```mermaid
flowchart TD
  DB[(Supabase PostgreSQL)] -->|Read orders, menus, customers tanpa PII| PY[6/ml Batch Pipeline Python]
  PY --> RFM[RFM Feature Engineering + K-Means]
  PY --> REC[Popularity Baseline / Item-CF / Implicit ALS]
  RFM -->|Atomic RPC publish_ml_model_run| DB
  REC -->|Atomic RPC publish_ml_model_run| DB
  DB -->|Active Published Run + Live Day Schedule| RUST[6/backend Rust Axum]
  RUST -->|GET /api/recommendations & /api/admin/ml/*| NEXT[6/frontend Next.js]
  NEXT -->|POST /api/recommendations/events dedup| RUST
```

**Keputusan Arsitektur Utama:**
- **Batch Processing Python + Serving oleh Rust:** model dilatih terjadwal (bukan setiap halaman dibuka), hasil disimpan ke PostgreSQL dan dipublikasikan secara atomik. Backend Rust memfilter hasil terhadap **jadwal menu aktif dan harga operasional terbaru** saat request datang. Tidak perlu layanan microservice API Python tambahan yang menambah biaya operasional VPS.
- **Privasi Data:** dataset ML hanya menggunakan `customer_id` (UUID) dan `menu_id`—tidak pernah memuat email atau nama lengkap.

---

## 3. Definisi Dataset & Feature Engineering

### Aturan Transaksi Valid
- **Disertakan:** pesanan pada tabel `orders` (pembayaran `Cash` yang sudah dikonfirmasi/lunas + pesanan `Kasbon` yang sah) dengan `customer_id IS NOT NULL`.
- **Dikecualikan:** `waiting_payments` yang belum dibayar, pesanan yang dibatalkan/dihapus, dan item non-makanan (`Alat Makan`, `Perlengkapan`) untuk rekomendasi menu utama.
- **Zona Waktu:** seluruh tanggal transaksi dan perhitungan *Recency* menggunakan **`Asia/Jakarta` (WIB)**.

### Feature Engineering
1. **RFM (Segmentasi):**
   - `Recency`: selisih hari sejak `order_date` valid terakhir hingga akhir periode analisis (`ML_ANALYSIS_DAYS`, default 90 hari).
   - `Frequency`: jumlah **`order_number` unik** (bukan jumlah baris item dalam satu pesanan).
   - `Monetary`: jumlah `total_price` transaksi valid pada periode analisis.
   - **Pra-pemrosesan:** pelanggan dengan 0 transaksi dipisahkan sebagai `Belum Cukup Data`; outlier ditangani dengan *clipping* persentil ke-99 + transformasi `log1p` + `StandardScaler`.
2. **Matriks Interaksi Pelanggan–Menu (Rekomendasi):**
   - Bobot interaksi `r_ui = log1p(total_qty)` agar pengulangan pesanan memperkuat preferensi tanpa didominasi 1 pesanan borongan ekstrem.

---

## 4. Alasan Pemilihan Algoritma & Baseline

| Model | Peran | Alasan Pemilihan |
| --- | --- | --- |
| **K-Means (RFM)** | Segmentasi Pelanggan | Ringan, mudah dijelaskan kepada admin lewat rata-rata R/F/M tiap centroid, seleksi jumlah cluster `k ∈ [2..5]` memakai `silhouette_score` + stabilitas ukuran cluster. Nama segmen diberikan **dinamis dari karakteristik centroid**, bukan asumsi nomor cluster tetap. |
| **Popularity Baseline** | Baseline & Cold-Start Fallback | Standar pembanding wajib sebelum mengklaim model personal lebih baik, sekaligus fallback jujur untuk pelanggan baru atau saat model belum tersedia. |
| **Item-Based CF (Cosine Similarity)** | Model Rekomendasi Utama | Cocok untuk katalog menu katering yang relatif kecil (~47 menu) dengan pola pembelian berulang (*repeat consumption* tetap diizinkan via `repeat_boost = 0.35`). |
| **Implicit ALS** | Model Pembanding | Faktorisasi matriks dengan pembobotan kepercayaan Hu–Koren–Volinsky ($c_{ui} = 1 + \alpha r_{ui}$) untuk menangkap preferensi laten saat kepadatan interaksi mencukupi. |

---

## 5. Evaluasi Temporal & Hasil Aktual (Dataset Sintetis Terisolasi)

> **Catatan Kejujuran Eksperimen:** Hasil di bawah berasal dari **dataset sintetis terisolasi (`is_synthetic: true`, seed `42`, 40 pelanggan, 292 transaksi)** yang dibuat khusus untuk reproduksi pengujian offline. Angka ini **bukan** klaim performa pada pelanggan produksi dan bukan klaim peningkatan penjualan.

### A. Segmentasi K-Means RFM (`seed=42`, window 90 hari)
- **Jumlah cluster terpilih:** `k = 3` (**Silhouette Score = `0.5700`**)
- **Ringkasan Segmen:**
  - *Pelanggan Setia & Bernilai Tinggi* (10 pelanggan): Avg Recency `4.1` hari, Avg Frequency `16.2x`, Avg Monetary `Rp 325.700`
  - *Pelanggan Rutin* (15 pelanggan): Avg Recency `17.4` hari, Avg Frequency `7.2x`, Avg Monetary `Rp 92.667`
  - *Pelanggan Sesekali / Perlu Perhatian* (11 pelanggan): Avg Recency `48.8` hari, Avg Frequency `2.0x`, Avg Monetary `Rp 27.273`
  - *Belum Cukup Data* (4 pelanggan baru tanpa transaksi valid)

### B. Evaluasi Rekomendasi Berbasis Waktu (`cutoff_date = 2026-11-21`, 228 train / 64 test, K = 5)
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

### Cara Mereproduksi Eksperimen
```powershell
cd E:\Antigravity\Catering\6\ml
python -m unittest discover -s tests -v
python -m ogi_ml.pipeline evaluate --source synthetic
```

---

## 6. Batasan Model & Rencana Pengembangan
- **Batasan Evaluasi Ketersediaan Historis:** database saat ini menyimpan jadwal menu mingguan aktif, belum menyimpan log snapshot ketersediaan harian di masa lalu, sehingga evaluasi offline menyaring terhadap status `is_active` saat ini.
- **Batasan Sinyal:** belum pernah membeli suatu menu tidak berarti pelanggan tidak menyukainya; model tidak menyimpulkan preferensi alergi, halal, atau kesehatan.
- **Pengukuran Dampak Nyata:** tabel `ml_recommendation_events` (dengan `event_id` unik anti-duplikasi) sudah disiapkan untuk mengukur CTR & konversi pembelian nyata di produksi sebelum mengklaim dampak bisnis.
- **Rencana Pengembangan:** mencatat snapshot jadwal menu harian historis, evaluasi A/B online pada produksi, dan penyesuaian *time-decay* untuk selera musiman.


## Pembaruan validasi dan kualitas data

Ekstraksi Supabase kini dipaginasi dengan urutan stabil dan cutoff created_at; kegagalan halaman menghentikan pipeline. RFM dengan fitur identik mempertahankan seluruh pelanggan berstatus insufficient_data. CLI membedakan --k evaluasi dengan --top-k hasil rekomendasi.

Funnel purchase baru hanya menghitung event purchase_verified dari pesanan sah di server/database. Cash menunggu pembayaran serta pembatalan tidak dihitung selesai, sedangkan Kasbon sah dihitung ketika order tercatat. Satu event merepresentasikan satu pasangan order-menu. Event legacy disimpan dan dikecualikan dari purchase terverifikasi. Metrik offline sintetis tetap bukan bukti kenaikan penjualan produksi.
