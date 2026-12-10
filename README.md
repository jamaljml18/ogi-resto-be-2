# Ogi Resto Backend (v6 — Rust / Axum)

Server REST API utama untuk aplikasi katering **Ogi Resto v6**, dibangun dengan **Rust (Axum 0.7 + Tokio + Reqwest)**. Backend ini menjadi gerbang tunggal otorisasi dan integritas data antara frontend Next.js dan database **Supabase PostgreSQL** (dengan dukungan mode JSON lokal untuk development & automated testing).

---

## 1. Tanggung Jawab & Fitur Utama (v6)

- **Autentikasi Pelanggan via Supabase Auth (`src/customer_auth.rs`)**:
  - Verifikasi `Authorization: Bearer <JWT>` langsung terhadap `${SUPABASE_URL}/auth/v1/user` disertai pemeriksaan status verifikasi serta deteksi provider terhubung (`has_google`, `has_password`, `has_real_email`).
  - **Pendaftaran Dua Mode (`POST /api/customer/auth/register`)**:
    - **Daftar Cepat Tanpa Email** (`email` kosong, wajib `username` unik): backend membuat akun via Supabase Admin API (`POST /auth/v1/admin/users`) dengan `email_confirm: true` dan alamat placeholder internal `@noemail.ogiresto.local` (tidak pernah dikirim ke browser) lalu langsung menerbitkan sesi login — **bebas dari batas *rate-limit* email `429`**.
    - **Daftar dengan Email Asli**: meneruskan pendaftaran ke `/auth/v1/signup?redirect_to=` untuk verifikasi email Supabase Auth.
  - **Sinkronisasi Identity Linking (Google ↔ Manual)**: saat akun manual menautkan akun Google lewat mekanisme resmi Supabase `linkIdentity`, `GET /api/customer/me` otomatis memutakhirkan email placeholder menjadi email Google terverifikasi (`admin_upgrade_placeholder_email`) serta menyinkronkan `customers.email` & `auth_provider` di database.
  - Login dengan **Email atau Nama Pengguna** (`POST /api/customer/auth/login`): resolusi `username -> email` dilakukan sepenuhnya di sisi server tanpa membocorkan email ketika kredensial salah (`401` generik).
  - Password 100% dikelola oleh Supabase Auth; backend tidak pernah menyimpan hash password pelanggan sendiri.
- **Profil Identitas Permanen, 11 Divisi Resmi, & Isolasi Data (`src/customers.rs`)**:
  - Setiap pelanggan terhubung ke `customer_id` (UUID stabil), 11 divisi resmi terkelola pada `public.divisions` (`ME`, `Production`, `PMC`, `PE`, `Quality`, `HR`, `BPM`, `COTG`, `Minos`, `Logistic`, `Finance` — migrasi `014`), perusahaan default `PT BMT`, serta pencatatan perubahan otomatis (`initial`, `correction`, `transfer`) melalui RPC atomik tanpa menulis ulang transaksi historis.
  - Endpoint `GET /api/customer/orders` mengembalikan bundel lengkap khusus `customer_id` yang login: `orders` (beserta status `kasbon_is_paid` per periode), `waiting_payments`, dan `kasbon_payments` (terisolasi ketat per `customer_id`).
- **Checkout Terverifikasi & Anti-Spoofing**:
  - Saat `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true`, `POST /api/orders` wajib menyertakan JWT pelanggan yang valid, menolak manipulasi `customer_id` dari payload (`403`), menghitung ulang harga dari master `menus`, menyimpan snapshot nama/perusahaan/divisi, serta mencatat atribusi event pembelian rekomendasi.
- **Penyajian Hasil Machine Learning & Pencatatan Event (`src/ml_store.rs`)**:
  - Membaca hasil training aktif dari tabel `ml_model_runs`, `ml_customer_segments`, dan `ml_customer_recommendations` (yang dipublikasikan oleh pipeline Python `ml/`).
  - Memfilter rekomendasi secara real-time terhadap menu aktif, ketersediaan hari (`order_day`), dan mengecualikan kategori `Alat Makan`, dengan fallback otomatis ke *Popularity Baseline* live apabila model belum tersedia atau pelanggan masih baru.
  - Menerima event rekomendasi (`impression`, `click`, `add_to_cart`, `purchase`) dengan deduplikasi `event_id` serta menyediakan agregasi funnel & segmen RFM untuk dashboard admin `/ogi`.
- **Kompatibilitas Penuh Fitur v5 & Data Lama**:
  - Autentikasi admin terpisah (HMAC-SHA256 24 jam) untuk portal `/ogi`.
  - Pemetaan identitas lama tertelusuri (`/api/admin/legacy-mappings`) tanpa menggabungkan nama ambigu secara otomatis.
  - Katalog & jadwal harian, edit pesanan (*optimistic locking*), **hapus pesanan atomik dengan sinkronisasi otomatis Kasbon Bulanan** (`DELETE /api/admin/orders/:orderNumber`), **toggle konfirmasi pembayaran otomatis Cash/Transfer** (`GET/PUT /api/admin/waiting-payments/settings`, default `false` = manual/Bot WA; `true` = langsung lunas ke `orders` tanpa Bot WA), kasbon bulanan, ekspor CSV aman (*CSV Injection guard*), dan riwayat pembayaran.

---

## 2. Struktur Folder & Modul

```text
backend/
├── migrations/
│   ├── 001..008_*.sql                     # Migrasi operasional dasar v5
│   ├── 009_customers_auth_profiles.sql    # Tabel customers, divisions, customer_profile_audit_logs
│   ├── 010_customer_identity_links.sql    # Kolom customer_id nullable, legacy mappings, & RPC WA atomik
│   ├── 011_ml_pipeline_tables.sql         # Tabel ml_model_runs, ml_customer_segments, recommendations, events
│   ├── 012_customer_username.sql          # Kolom username & indeks unik case-insensitive
│   ├── 013_customer_security_and_attribution.sql # RPC atomik profil/legacy mapping & atribusi pembelian terverifikasi
│   ├── 014_divisions_official_list.sql    # Penetapan 11 divisi resmi aktif (non-destruktif & idempoten)
│   ├── 015_admin_delete_order.sql         # RPC atomik hapus pesanan + sinkronisasi otomatis Kasbon Bulanan
│   └── 016_app_settings_waiting_auto.sql  # Tabel app_settings & default toggle auto-konfirmasi menunggu bayar (false)
├── src/
│   ├── main.rs & lib.rs                   # Bootstrap server Axum & ekspor modul
│   ├── server.rs                          # Seluruh routing & HTTP handler pelanggan, rekomendasi, & admin
│   ├── db.rs                              # Akses Supabase PostgREST/RPC & mode JSON lokal
│   ├── customer_auth.rs                   # Verifikasi JWT Supabase, signup/login proxy, error mapping
│   ├── customers.rs                       # Validasi profil, username, & inferensi tipe perubahan audit
│   ├── ml_store.rs                        # Penyajian rekomendasi/segmen, live fallback, & agregasi admin ML
│   ├── auth.rs                            # Autentikasi admin HMAC-SHA256 stateless
│   ├── kasbon.rs, identity.rs, waiting_payments.rs, order_editing.rs, csv_util.rs, ...
├── tests/
│   └── api_integration.rs                 # 13 integration tests (auth, anti-spoofing, kasbon, hapus order, auto-confirm toggle, WA, ML fallback)
├── schema.sql                             # Skema referensi penuh Supabase
├── Cargo.toml                             # Dependensi Rust
└── .env.example                           # Template environment
```

---

## 3. Daftar Endpoint Utama v6

### Publik & Autentikasi Pelanggan
| Method & Path | Akses | Fungsi |
| --- | --- | --- |
| `GET /api/health` | Publik | Cek status layanan backend. |
| `GET /api/menus` | Publik | Daftar menu aktif beserta jadwal harian. |
| `GET /api/divisions` | Publik | Daftar divisi terkelola untuk form profil. |
| `POST /api/customer/auth/register` | Publik | Daftar akun (Nama Lengkap, Username unik, Password, Email opsional) via Supabase Auth / Admin API. |
| `POST /api/customer/auth/login` | Publik | Login dengan Email **atau** Username + Password via Supabase Auth. |
| `GET /api/customer/me` | Customer JWT | Mengambil/menyinkronkan profil pelanggan, status `has_google`/`has_password`/`has_real_email`, & daftar 11 `divisions`. |
| `PUT /api/customer/profile` | Customer JWT | Memperbarui nama, username, perusahaan, divisi, & lokasi + audit log. |
| `GET /api/customer/orders` | Customer JWT | Bundel riwayat milik sendiri (`orders`, `waiting_payments`, `kasbon_payments`). |
| `POST /api/orders` | Customer JWT* | Membuat pesanan Kasbon atau Cash/Transfer (*wajib JWT saat `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true`). |
| `GET /api/recommendations` | Opsional JWT | Rekomendasi menu aktif sesuai hari (`?day=Senin&limit=6`) dengan fallback populer. |
| `POST /api/recommendations/events` | Opsional JWT | Mencatat event `impression`, `click`, `add_to_cart` ter-deduplikasi (`event_id`). |

### Portal Admin (`/ogi` — Wajib Admin Bearer Token)
| Method & Path | Fungsi |
| --- | --- |
| `POST /api/admin/login` | Login admin (token HMAC-SHA256). |
| `GET/POST/PUT/DELETE /api/admin/menus`, `PUT /api/admin/menus/schedule` | CRUD menu & jadwal harian. |
| `GET/PUT/PATCH/DELETE /api/admin/orders`, `/:orderNumber/items`, `/:orderNumber/customer`, `/:orderNumber`, `/export-csv` | Kelola pesanan, edit item/nama, hapus pesanan (otomatis sinkron Kasbon Bulanan), & ekspor CSV. |
| `GET /api/admin/waiting-payments`, `GET/PUT /api/admin/waiting-payments/settings`, `POST /api/admin/waiting-payments/:orderNumber/pay`, `DELETE /api/admin/waiting-payments/:orderNumber` | Daftar menunggu bayar, toggle konfirmasi otomatis (default `false` manual/Bot WA; `true` otomatis lunas tanpa Bot WA), konfirmasi manual, & pembatalan. |
| `GET /api/admin/kasbon`, `PUT /api/admin/kasbon/payment`, `GET /api/admin/kasbon/csv` | Matriks kasbon bulanan & pelunasan. |
| `GET/POST /api/admin/divisions` | Kelola daftar divisi resmi. |
| `GET/POST /api/admin/legacy-mappings` | Pemetaan tertelusuri riwayat transaksi lama ke `customer_id`. |
| `GET /api/admin/ml/segments` | Ringkasan & daftar segmen RFM K-Means (pencarian & filter). |
| `GET /api/admin/ml/recommendations` | Metrik offline vs baseline, funnel event rekomendasi, & minat menu per segmen. |

---

## 4. Konfigurasi Environment (`.env`)

Salin `.env.example` menjadi `.env`:

| Variabel | Wajib | Keterangan |
| --- | --- | --- |
| `PORT` | Opsional | Port HTTP backend (default `5000`). |
| `ADMIN_USERNAME` | Ya | Username login portal admin `/ogi`. |
| `ADMIN_PASSWORD` | Ya | Password login portal admin `/ogi`. |
| `JWT_SECRET` | Ya | Kunci rahasia token admin HMAC-SHA256. |
| `SUPABASE_URL` | Produksi | URL project Supabase (`https://<PROJECT_REF>.supabase.co`). Kosongkan untuk mode JSON lokal. |
| `SUPABASE_KEY` | Produksi | **`service_role` key** Supabase (server-only, jangan ditaruh di frontend). |
| `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT` | Produksi | Set `true` agar `POST /api/orders` mewajibkan JWT pelanggan terverifikasi. |
| `WHATSAPP_VERIFY_TOKEN`, `WHATSAPP_APP_SECRET`, `WHATSAPP_PHONE_NUMBER_ID` | Opsional | Hanya diperlukan jika mengaktifkan webhook Meta Cloud API. |

---

## 5. Migrasi Database, Menjalankan, & Pengujian

Jalankan migrasi `009`, `010`, `011`, `012`, `013`, `014`, `015`, dan `016` secara berurutan pada **Supabase SQL Editor** setelah backup database. Agar tombol **Hubungkan Google** di halaman Ubah Profil aktif, nyalakan toggle **Enable Manual Linking** di **Supabase Dashboard → Authentication → Settings / Sign In**.

```powershell
# Development (http://localhost:5000)
cargo run

# Build produksi
cargo build --release

# Menjalankan 13 integration & unit tests (offline, mode local store)
cargo test
```

### Pengujian yang Tercakup (`tests/api_integration.rs`)
- Batas otorisasi pelanggan vs admin (pelanggan ditolak mengakses `/api/admin/*` dan data pelanggan lain).
- Validasi keunikan `username` dan penolakan *fail-closed* untuk identifier tidak dikenal.
- Checkout memakai identitas profil terverifikasi dan menolak manipulasi `customer_id` (`403`).
- Alur `waiting_payments`, toggle konfirmasi otomatis Cash/Transfer (`autoConfirm` default `false` → `true` langsung melunasi & masuk `orders`), hapus pesanan sinkron Kasbon Bulanan, kasbon bulanan, ekspor CSV aman, legacy mapping, dan fallback + deduplikasi event rekomendasi.
