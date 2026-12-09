# Panduan Operasional, Integrasi, & Deployment Ogi Resto (`6/`)

Dokumen ini menjadi panduan lengkap untuk menjalankan, mengonfigurasi, memigrasikan, menguji, dan mengoperasikan **Ogi Resto v6** di folder `6/` tanpa mengubah folder `5/`.

---

## 1. Struktur Proyek (`6/`)

| Folder | Teknologi | Peran |
| --- | --- | --- |
| `6/frontend` | Next.js 16.5 (Static Export `output: 'export'`), React 19.3 | Aplikasi pelanggan (Login/Register, Profil, Menu, Rekomendasi) & Portal Admin (`/ogi`) |
| `6/backend` | Rust, Axum 0.7, Tokio, Reqwest | REST API, verifikasi token Supabase Auth (`RequireCustomer`), otorisasi admin (`RequireAdmin`), checkout, kasbon, & penyajian hasil ML |
| `6/whatsapp-bot` | Node.js 22+, Baileys `7.0.0-rc14` | Worker chat pribadi WhatsApp (`+62 851-8170-0991`), antrean persisten terenkripsi, pencatatan pembayaran via RPC Supabase |
| `6/ml` | Python 3.10+, NumPy, SciPy, scikit-learn, Pandas | Batch pipeline ML tradisional: K-Means RFM, Item-Based Collaborative Filtering, Implicit ALS, evaluasi temporal, & publikasi atomik |
| `6/docs` | Markdown | Dokumentasi operasional, deployment VPS, dan studi kasus portofolio ML |

---

## 2. Variabel Environment (Placeholder)

> **Keamanan:** Jangan pernah menyimpan password, `.env`, `SUPABASE_KEY` (`service_role`), atau `client_secret` ke Git atau dokumentasi.

### A. `6/frontend/.env.local` (Publik / Browser)
```env
NEXT_PUBLIC_API_URL=/api
NEXT_PUBLIC_SUPABASE_URL=https://your-project-ref.supabase.co
NEXT_PUBLIC_SUPABASE_ANON_KEY=your_supabase_anon_publishable_key
NEXT_PUBLIC_CUSTOMER_AUTH_ENABLED=true
```
- `NEXT_PUBLIC_API_URL`: `/api` untuk dev lokal (rewrite ke `localhost:5000`); ganti ke `https://<domain-api>/api` saat build static export produksi.
- `NEXT_PUBLIC_SUPABASE_URL` & `NEXT_PUBLIC_SUPABASE_ANON_KEY`: dipakai browser untuk Google PKCE & Email/Password via Supabase Auth. **Jangan gunakan `service_role` di sini.**

### B. `6/backend/.env` (Server Rahasia)
```env
PORT=5000
SUPABASE_URL=https://your-project-ref.supabase.co
SUPABASE_KEY=your_supabase_service_role_or_secret_key
ADMIN_USERNAME=ogi
ADMIN_PASSWORD=replace_with_strong_password
JWT_SECRET=replace_with_random_64_hex_secret
CUSTOMER_AUTH_REQUIRED=true
```

### C. `6/whatsapp-bot/.env` (Worker Rahasia)
```env
SUPABASE_URL=https://your-project-ref.supabase.co
SUPABASE_KEY=your_supabase_service_role_or_secret_key
WA_BOT_MODE=private
WA_BOT_ENABLED=true
WA_BOT_TARGET_PHONE=6285181700991
WA_BOT_SESSION_KEY=replace_with_64_hex_characters
```

### D. `6/ml/.env` (Batch Job ML Rahasia)
```env
SUPABASE_URL=https://your-project-ref.supabase.co
SUPABASE_KEY=your_supabase_service_role_or_secret_key
ML_ANALYSIS_DAYS=90
ML_TOP_K=6
```

---

## 3. Konfigurasi Autentikasi Google & Email/Password (Supabase Auth)

Karena frontend memakai **Static Export (`output: 'export'`, `trailingSlash: true`)**, seluruh callback OAuth dan reset password ditangani di sisi client melalui halaman statis `/auth/callback/` dan `/auth/reset/` menggunakan **PKCE S256**.

### A. Konfigurasi Google OAuth
1. Buka **Google Cloud Console → APIs & Services → OAuth consent screen**:
   - Pilih *External* (atau *Internal* jika khusus Google Workspace perusahaan).
   - Isi nama aplikasi (`Ogi Resto`), email dukungan, dan *Authorized domains* (`supabase.co` + domain produksi Anda).
   - Untuk produksi agar semua pelanggan bisa login (bukan hanya Test Users), klik **Publish App**.
2. Buka **Credentials → Create Credentials → OAuth client ID (Web application)**:
   - **Authorized JavaScript origins**: `http://localhost:3000` dan `https://<domain-produksi>`.
   - **Authorized redirect URIs**: `https://<your-project-ref>.supabase.co/auth/v1/callback`.
   - Salin **Client ID** dan **Client Secret**.
3. Buka **Supabase Dashboard → Authentication → Providers → Google**:
   - Aktifkan Google, masukkan **Client ID** dan **Client Secret**.
4. Buka **Supabase Dashboard → Authentication → URL Configuration**:
   - **Site URL**: `https://<domain-produksi>` (atau `http://localhost:3000` saat lokal).
   - **Redirect URLs**: tambahkan:
     - `http://localhost:3000/auth/callback/`
     - `http://localhost:3000/auth/reset/`
     - `https://<domain-produksi>/auth/callback/`
     - `https://<domain-produksi>/auth/reset/`

### B. Email/Password & Perbedaan Development vs Produksi (SMTP)
- **Development:** Supabase Auth menyediakan email bawaan dengan batas rate sangat rendah (hanya cocok untuk uji coba kecil).
- **Produksi:** Aktifkan **Custom SMTP** di **Supabase Dashboard → Project Settings → Auth → SMTP Settings** (misalnya Resend, Postmark, Brevo, atau SMTP kantor) dengan domain pengirim terverifikasi SPF/DKIM agar email verifikasi pendaftaran dan reset password tidak masuk spam atau terkena rate-limit.
- Pastikan opsi **Confirm email** di Supabase Auth aktif agar akun belum terverifikasi tidak dapat memesan (diverifikasi ulang juga oleh backend Rust melalui `email_confirmed_at`).

---

## 4. Migrasi Database (`009` sampai `013`) & Pemetaan Data Lama

### Dampak Perubahan
- `009_customers_auth_profiles.sql`: menambah tabel `divisions`, `customers`, dan `customer_profile_history`. Tidak mengubah tabel lama.
- `010_customer_identity_links.sql`: menambah kolom nullable `customer_id` pada `orders`, `waiting_payments`, `history_payments`, `kasbon_payments`; tabel `customer_legacy_mappings`; serta pembaruan RPC `create_waiting_order`, `settle_waiting_order`, dan `record_payment_and_settle_waiting` (termasuk deteksi kecocokan ambigu). Data lama (`customer_id IS NULL`) tetap tersedia untuk admin; pelanggan hanya melihat data dengan kepemilikan customer_id yang sah.
- `011_ml_pipeline_tables.sql`: menambah tabel `ml_model_runs`, `ml_customer_segments`, `ml_segment_summaries`, `ml_menu_recommendations`, `ml_segment_menu_affinity`, `ml_recommendation_events`, dan RPC `publish_ml_model_run`.

### Backup Sebelum Migrasi
1. Buat backup melalui **Supabase Dashboard → Database → Backups** atau `pg_dump --format=custom` sebelum menjalankan SQL.
2. Catat jumlah baris awal sebagai pemeriksaan pra-migrasi:
```sql
SELECT 'orders' AS tbl, count(*) FROM public.orders
UNION ALL SELECT 'waiting_payments', count(*) FROM public.waiting_payments
UNION ALL SELECT 'history_payments', count(*) FROM public.history_payments
UNION ALL SELECT 'kasbon_payments', count(*) FROM public.kasbon_payments;
```
3. Jalankan berurutan di Supabase SQL Editor: `009` → `010` → `011`.
4. Pemeriksaan pasca-migrasi: pastikan jumlah baris tabel lama tetap identik dan tabel baru `customers`, `divisions`, `ml_model_runs` tersedia.
5. **Pemulihan:** Karena migrasi bersifat aditif (tidak menghapus kolom/data lama), pemulihan cukup mengembalikan backup pra-migrasi atau menghentikan pemakaian tabel baru jika terjadi kendala.

### Pemetaan Identitas Data Lama
- Jangan pernah menggabungkan 2 pelanggan hanya karena string nama mirip/sama.
- Setelah pelanggan mendaftar & melengkapi profil, admin dapat memetakan pesanan historis (`customer_id IS NULL`) secara tertelusuri melalui endpoint admin `POST /api/admin/legacy-mappings` dengan menyertakan `customer_id`, identitas lama (`legacy_user_name`, `legacy_company`, `legacy_division`), dan catatan verifikasi (`notes`).

---

## 5. Penautan Baileys ke WhatsApp Pribadi (`+62 851-8170-0991`)

1. Pastikan `6/whatsapp-bot/.env` memakai `WA_BOT_MODE=private`, `WA_BOT_TARGET_PHONE=6285181700991`, dan `WA_BOT_SESSION_KEY` 64-hex.
2. Uji konfigurasi tanpa terhubung ke WhatsApp:
   ```powershell
   cd E:\Antigravity\Catering\6\whatsapp-bot
   npm.cmd run check
   ```
3. Jika sebelumnya sesi tertaut ke nomor lain, tautkan ulang secara aman tanpa menghapus antrean tertunda:
   - Jalankan `node worker.mjs --reset-session --confirm-reset` (atau `npm.cmd run code` untuk pairing kode telepon).
   - Pindai QR / masukkan kode dari HP yang memegang akun **`+62 851-8170-0991`**.
4. **Batas Validasi Pembayaran (Wajib Dipahami):**
   - Bot memproses **foto dengan caption tepat 4 baris** (`/bayar`, Nama, Perusahaan, Divisi) dari chat pribadi (`@s.whatsapp.net` maupun `@lid`), mengabaikan grup `@g.us`, teks tanpa foto, dan pesan sendiri.
   - Parsing caption dan penerimaan foto **bukan verifikasi mutasi bank**. Jika ada kecocokan ambigu, sistem menandai `needs_admin_review` agar ditinjau admin.

---

## 6. Menjalankan Aplikasi & Pipeline ML Secara Lokal

```powershell
# 1. Backend Rust
cd E:\Antigravity\Catering\6\backend
cargo run

# 2. Frontend Next.js
cd E:\Antigravity\Catering\6\frontend
npm.cmd run dev

# 3. Pipeline ML Python (Evaluasi dataset sintetis aman)
cd E:\Antigravity\Catering\6\ml
python -m unittest discover -s tests -v
python -m ogi_ml.pipeline evaluate --source synthetic

# 4. Training & Publikasi ke Supabase (terjadwal / manual setelah .env ML diisi)
python -m ogi_ml.pipeline train --source supabase --model item_cf --publish
```

### Penjadwalan Produksi di VPS (systemd timer)
- Jalankan `python3 -m ogi_ml.pipeline train --source supabase --model item_cf --publish` terjadwal (misal 1× sehari pukul `05:30 WIB` sebelum jam pesan sarapan/makan siang) menggunakan `systemd` service + timer agar model tidak pernah dilatih saat pelanggan membuka halaman.
- Publikasi memakai RPC `publish_ml_model_run` secara atomik; jika job gagal, hasil aktif sebelumnya tetap dipakai dan frontend tetap memiliki fallback **Menu Populer Tersedia**.

---

## 7. Skenario Uji Penerimaan Pengguna (UAT)
1. **Register Email/Password:** daftar → terima pesan verifikasi → login sebelum verifikasi ditolak → setelah verifikasi diarahkan ke *Lengkapi Profil*.
2. **Login Google:** klik *Lanjutkan dengan Google* → selesai di `/auth/callback/` → pengguna baru diarahkan ke *Lengkapi Profil* dengan saran nama awal Google; pengguna lama langsung masuk ke menu utama tanpa kehilangan profil.
3. **Checkout & Profil:** identitas otomatis terisi (Nama, Perusahaan default `PT BMT`, Divisi); ubah profil tidak mengubah snapshot pesanan lama; manipulasi `customer_id` ditolak backend (`403`).
4. **Pembayaran WhatsApp Pribadi:** tombol *Salin Format & Buka WhatsApp* membuka `https://wa.me/6285181700991`, kirim foto + caption 4 baris → tercatat otomatis.
5. **Rekomendasi & Admin ML:** bagian *Rekomendasi untuk Anda* hanya menampilkan menu makanan aktif pada hari pilihan (tanpa *Sendok*), dan tab admin **Analitik ML** menampilkan segmen RFM + metrik evaluasi & funnel event.


## 8. Pembaruan keamanan dan perbaikan Desember 2026

### Urutan penerapan
1. Backup database melalui mekanisme yang sudah dijelaskan. Catat jumlah transaksi dan pelanggan. Jika database sudah sampai migrasi 012, jalankan hanya `backend/migrations/013_customer_security_and_attribution.sql` melalui operator database. Instalasi baru memakai schema bootstrap lalu 009?013 secara berurutan.
2. Migrasi 013 menambah RPC profil/audit atomik, pemetaan historis atomik, tabel atribusi pending, flag `purchase_verified`, dan trigger analytics pada orders. Tidak ada penggabungan identitas otomatis atau penghapusan transaksi.
3. Setelah migrasi berhasil, restart backend menggunakan kode terbaru, build frontend, dan unggah hasil build. Bot tetap memakai Baileys; RPC pembayaran yang sudah digunakan akan memicu trigger baru tanpa mengganti nomor atau format caption.
4. `CUSTOMER_AUTH_REQUIRED=true` dan `NEXT_PUBLIC_CUSTOMER_AUTH_ENABLED=true` tetap diperlukan. Tidak ada secret baru. ML memakai `ML_ANALYSIS_DAYS` dan `ML_TOP_K`; CLI `--days`/`--top-k` mengalahkan environment. `--k` mengatur K evaluasi dan model ALS bernama `implicit_als`.
5. Jika rollback aplikasi diperlukan, pertahankan tabel atribusi dan data audit. Jangan otomatis menghapus kolom/tabel baru. Rollback penuh database dilakukan dari backup melalui operator dengan penilaian transaksi yang masuk setelah backup.

### Kepemilikan kasbon dan data historis
- Profil yang diedit pelanggan tidak pernah menjadi bukti kepemilikan kasbon. Akses pelanggan hanya melalui `customer_id`.
- Saat admin menyimpan status kasbon baru, backend mengaitkan pembayaran hanya jika seluruh pesanan kelompok/periode itu memiliki satu pemilik yang sama. Kelompok ambigu tetap perlu ditinjau admin.
- Catatan lama yang masih NULL tidak terlihat oleh pelanggan sampai admin meninjau identitas dan membuat pemetaan melalui endpoint admin `/api/admin/legacy-mappings` yang sudah ada. Tidak ada UI pemetaan baru dalam perbaikan ini.
- Payload mapping: `customer_id`, `legacy_user_name`, `legacy_company`, `legacy_division`, `notes`. Gunakan token admin dan HTTP POST. Verifikasi nama historis, akun tujuan, serta seluruh periode terkait terlebih dahulu. Mapping memperbarui orders, waiting_payments, history_payments, kasbon_payments dan audit dalam satu transaksi. Konflik pemilik menghentikan seluruh perubahan.
- Perubahan nama profil tidak mengubah snapshot transaksi; status kasbon dicocokkan per identitas snapshot dan periode. Satu kelompok lunas tidak melunasi kelompok lain. Ringkasan menampilkan sebagian lunas dan sisa tagihan bila relevan.

### Sesi dan data browser lama
- Sesi diperbarui sebelum request pelanggan dan secara berkala; refresh bersamaan dideduplicasi. Browser yang mendukung Web Locks juga menyelaraskan refresh antar-tab.
- Gangguan jaringan refresh tidak menghapus sesi. Logout menggagalkan hasil refresh lama. Request tulis tidak diulang akibat timeout; retry sekali hanya untuk respons autentikasi 401 sebelum handler memproses request.
- Pesanan pending baru disimpan sebagai `ogi_waiting_payment:<customer_id>`. Logout membersihkan state tampilan, tanpa menghapus transaksi server atau penyimpanan milik pelanggan tersebut.
- Key lama `ogi_waiting_payment` tanpa pemilik dipertahankan, tetapi tidak otomatis diklaim akun yang login. Jika pembayaran lama tidak muncul pada popup, pelanggan memakai riwayat miliknya atau meminta admin memeriksa transaksi. Admin meninjau transaksi legacy yang belum dipetakan.

### Aturan analytics pembelian
- Endpoint browser menerima impression, click, add_to_cart. Purchase dikirim browser akan ditolak.
- Atribusi memerlukan impression dengan request_id, menu_id, dan pemilik yang sama; menu harus benar-benar ada pada pesanan. Analytics mengambil source/model dari impression tersimpan.
- Cash pending tidak dihitung sebagai pembelian selesai. Ketika admin atau bot memindahkannya ke orders, trigger menerbitkan purchase terverifikasi. Kasbon sah dihitung saat order tercatat, tanpa menunggu pelunasan bulanan.
- Pembelian dihitung satu event per order-menu, bukan per porsi dan bukan jumlah order unik. Retry tidak menambah event kedua. Pembatalan pending tidak dihitung.
- Event purchase lama tetap disimpan dengan `purchase_verified=false` dan tidak masuk funnel pembelian terverifikasi. Angka sebelum/sesudah perubahan ini tidak langsung sebanding.
- Jika analytics gagal saat pembayaran, pembayaran tetap dapat berhasil. Atribusi yang berhasil tersimpan dapat direkonsiliasi secara idempoten oleh operator dengan `SELECT public.emit_order_purchase_events('NOMOR-PESANAN-YANG-DITINJAU');`. Jika pendaftaran atribusi sendiri gagal sebelum tersimpan, analytics dapat kehilangan atribusi tersebut; log backend mencatat kegagalannya.
- Retensi model belum otomatis. Gunakan `flock` atau satu service training di VPS untuk menghindari training tumpang tindih. Pemulihan run `running` yang ditinggalkan dijelaskan di `ml/README.md`.

### Pemeriksaan lokal yang dapat diulang
```powershell
# Dalam 6/backend; target terpisah jika executable development sedang berjalan
cargo test --offline --target-dir target/review
python -B tests/postgres_regression.py
# Dalam 6/frontend
npm.cmd test
npm.cmd run lint
npm.cmd run build
# Dalam 6/ml
python -B -m unittest discover -s tests -v
python -B -m ogi_ml.pipeline evaluate --source synthetic --k 5
# Dalam 6/whatsapp-bot
npm.cmd test
```
Runner PostgreSQL membutuhkan PostgreSQL lokal (psql/initdb/pg_ctl), membuat cluster sementara pada loopback dengan port acak, menjalankan SQL sintetis, lalu menghentikan dan membersihkannya. Runner tidak membaca `.env` aplikasi dan tidak memakai database produksi.

### UAT setelah penerapan
1. A dan B login bergantian pada browser sama. Pesanan pending, keranjang, dan identitas checkout tidak terbawa; A dapat memulihkan pending miliknya setelah login kembali.
2. A mengganti nama/divisi menyerupai B: endpoint riwayat A tetap tidak mengembalikan kasbon B.
3. Admin melunasi kasbon: pelanggan melihat periode yang tepat. Uji pelanggan dengan dua kelompok historis dan hanya satu yang lunas.
4. Biarkan tab terbuka sampai token kedaluwarsa; checkout tetap menggunakan sesi yang diperbarui. Uji putus jaringan sementara dan logout saat refresh berlangsung.
5. Login menggunakan username biasa, kapitalisasi berbeda, titik, underscore, dan strip. Username duplikat ditolak.
6. Klik rekomendasi lalu pesan Cash. Funnel belum bertambah purchase saat waiting; konfirmasi admin/Baileys menambah tepat satu event per item. Pembatalan tidak menambah purchase.
7. Evaluasi sintetis memakai --k dan model implicit_als dapat dijalankan. Dataset RFM identik tetap menampilkan seluruh pelanggan sebagai belum cukup variasi data.

Pengujian lokal tidak menggantikan UAT Google OAuth, SMTP, dan penerimaan pesan nyata pada akun WhatsApp produksi.
