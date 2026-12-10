# Dokumentasi Arsitektur, Komunikasi, & Struktur Data Ogi Resto (v6)

Dokumen ini menjelaskan arsitektur teknis menyeluruh sistem katering **Ogi Resto v6** yang terdiri atas empat komponen sejajar:

- **`frontend/`** — Aplikasi web pelanggan & portal admin berbasis **Next.js 16.5 (App Router, Static Export) + React 19**.
- **`backend/`** — Server HTTP REST API berbasis **Rust (Axum 0.7 + Tokio + Reqwest)**.
- **`whatsapp-bot/`** — Worker independen berbasis **Node.js 22+ & Baileys v7** untuk membaca foto bukti pembayaran (`/bayar`) melalui **chat pribadi WhatsApp** (`+62 851-8170-0991`).
- **`ml/`** — Pipeline batch **Machine Learning tradisional** berbasis **Python 3.10+** (*K-Means RFM* untuk segmentasi pelanggan, serta *Popularity Baseline*, *Item-Based Collaborative Filtering*, dan *Implicit ALS* untuk rekomendasi menu).

---

## 1. Gambaran Arsitektur Sistem Menyeluruh

Browser pelanggan dan admin **tidak pernah** menyimpan `service_role` key ataupun mengakses tabel bisnis Supabase secara langsung. Browser hanya memanggil endpoint publik **Supabase Auth** (`anon` key) untuk OAuth Google PKCE, reset password, refresh token, dan logout; sementara seluruh operasi data bisnis (profil, riwayat pesanan, checkout, rekomendasi, dan portal admin) melewati **Backend Rust**. Worker **WhatsApp Bot** dan **Pipeline ML Python** berjalan sebagai proses terpisah yang berkomunikasi langsung ke **Supabase PostgreSQL** menggunakan `service_role` key server-side.

```mermaid
flowchart LR
    subgraph Client["Browser (HP / Desktop)"]
        CustUI["Halaman Pelanggan (/)\nAuth, Menu, Riwayat"]
        AdminUI["Portal Admin (/ogi)\n6 Tab + Analitik ML"]
    end

    subgraph FE["Frontend (Next.js 16.5 / Static Export)"]
        Views["Views (React UI + Buku 3D)"]
        Presenters["Presenters (React Hooks)"]
        Models["Models (apiClient & customerAuthModel)"]
        Views <--> Presenters
        Presenters <--> Models
    end

    subgraph AuthCloud["Autentikasi Eksternal"]
        Google["Google OAuth 2.0"]
        SupaAuth["Supabase Auth (/auth/v1/*)"]
        Google <--> SupaAuth
    end

    subgraph BE["Backend API (Rust / Axum :5000)"]
        Router["Axum Router + CORS + Limit 1MB"]
        AuthLayer["RequireAdmin (HMAC) & RequireCustomer (Supabase JWT)"]
        Domain["Domain (Pricing, Customers, Kasbon, Grouping, CSV, ML Store)"]
        DbLayer["Db Abstraction (Supabase PostgREST/RPC / Local JSON)"]
        Router --> AuthLayer --> Domain --> DbLayer
    end

    subgraph DB["Penyimpanan Data"]
        Supabase[("Supabase PostgreSQL\nMigrasi 001-015 + RPC + RLS")]
        LocalJson[("data/store.json\n(Mode Dev/Test Lokal)")]
    end

    subgraph WA["Pembayaran WhatsApp Pribadi"]
        WAPriv["Chat Pribadi +62 851-8170-0991"]
        WABot["whatsapp-bot (Baileys v7)\nPairing Code + AES-256-GCM Queue"]
        WAPriv --> WABot
    end

    subgraph ML["Batch ML Pipeline (Python 3.10+)"]
        MLPipe["ogi_ml (RFM K-Means, Item-CF, ALS)\nPublikasi Atomik ke ml_*"]
    end

    CustUI --> Views
    AdminUI --> Views
    Models -- "OAuth PKCE / Reset / Refresh (anon key)" --> SupaAuth
    Models -- "HTTP/JSON + Bearer JWT" --> Router
    AuthLayer -- "Verifikasi JWT (/auth/v1/user)" --> SupaAuth
    DbLayer -- "HTTPS + service_role" --> Supabase
    DbLayer -. "Fallback Dev/Test" .-> LocalJson
    WABot -- "HTTPS RPC record_payment_and_settle_waiting" --> Supabase
    MLPipe -- "Batch Read orders / Write ml_*" --> Supabase
```

### Prinsip Desain Utama (v6)
1. **Autentikasi Terverifikasi & Pemisahan Hak Akses**:
   - Password pelanggan 100% dikelola oleh **Supabase Auth**. Login *username* di-resolve aman di sisi server (`POST /api/customer/auth/login`) tanpa membocorkan email.
   - Pelanggan (`RequireCustomer`) terisolasi ketat: hanya dapat membaca/mengubah profil serta riwayat pesanan miliknya sendiri, dan ditolak mengakses `/api/admin/*` (`401`/`403`).
   - Admin (`/ogi`, `RequireAdmin`) memakai token stateless HMAC-SHA256 terpisah; akun pelanggan tidak pernah memperoleh hak admin.
2. **Otoritas Identitas, Harga, & Status di Server**:
   - Total harga keranjang di browser hanya pratinjau. Backend selalu menghitung ulang harga dari tabel `menus`.
   - Saat `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true`, checkout memakai `customer_id` dan profil terverifikasi dari JWT, serta menolak manipulasi `customer_id` dari payload (`403`).
3. **Fail-Closed Security**:
   - Ketika `SUPABASE_URL` terkonfigurasi, backend wajib memakai `service_role` / secret key (menolak kunci publik `anon`/`sb_publishable_`).
   - Seluruh tabel operasional dan ML mengaktifkan RLS (*Row Level Security*) dengan pencabutan akses `PUBLIC`, `anon`, dan `authenticated`.
4. **Pemisahan Alur Pembayaran**:
   - **Kasbon** → masuk langsung ke `orders` dan terhitung dalam **Kasbon Bulanan**.
   - **Cash / Transfer** → masuk ke `waiting_payments` sampai dikonfirmasi oleh foto + caption 4 baris `/bayar` di chat pribadi WhatsApp `+62 851-8170-0991` (atau tombol **Bayar** admin), lalu dipindahkan secara atomik ke `orders`.
5. **Kompatibilitas Data Lama & Normalisasi Identitas**:
   - Kolom `customer_id` pada tabel transaksi bersifat *nullable* agar transaksi v5 tetap terbaca utuh. Pemetaan historis dilakukan eksplisit dan tertelusuri lewat `customer_legacy_mappings` (tidak menggabungkan nama ambigu secara otomatis).
   - Normalisasi nama perusahaan (`PT Bright Mobile Telecommunication(s)` / `pt bmt`) diseragamkan menjadi **`PT BMT`**.

---

## 2. Arsitektur Frontend (`frontend/`)

Frontend menerapkan pola **MVP (Model–View–Presenter)** di dalam `app/` dan dibangun sebagai **Static Export** (`output: 'export'`, `trailingSlash: true`).

### 2.1 Entry Points & Static Routes
- `app/layout.js` — Root layout, metadata, dan tipografi (*Playfair Display*, *Plus Jakarta Sans*, *Outfit*).
- `app/page.js` — Halaman pelanggan: gerbang autentikasi & profil, buku menu 3D, rekomendasi personal/populer, checkout terverifikasi, pelacakan pembayaran, serta halaman **Riwayat Pesanan & Matriks Kasbon**.
- `app/auth/callback/page.js` — Callback klien `/auth/callback/` untuk pertukaran kode OAuth Google PKCE (`S256`) dan tautan verifikasi email.
- `app/auth/reset/page.js` — Halaman klien `/auth/reset/` untuk menetapkan password baru melalui token recovery Supabase.
- `app/ogi/page.js` — Portal admin `/ogi` dengan 6 tab workspace (termasuk **Analitik ML**).

### 2.2 Lapisan Models (`app/models/`)
| File | Tanggung Jawab |
| --- | --- |
| `apiClient.js` | Wrapper `fetch` terpusat (`apiRequest`, `queryString`, `downloadCsv`), menyuntikkan header `Authorization: Bearer <token>`. |
| `customerAuthModel.js` | Klien Supabase Auth sisi browser: PKCE `S256` + deduplikasi React Strict Mode (`inFlightPkceByCode`), proxy register (email opsional) & login username ke backend, `startLinkGoogle` (Identity Linking PKCE), `updateAccountEmail`, `setAccountPassword`, reset password (`?redirect_to=`), refresh token, dan logout. |
| `customerModel.js` | Klien endpoint profil (`/customer/me`, `/customer/profile`), riwayat pesanan (`/customer/orders`), rekomendasi (`/recommendations`, `/recommendations/events`), divisi, legacy mappings, & analitik ML admin. |
| `authModel.js` | Login admin (`POST /auth/login`) dan validasi sesi admin (`GET /admin/session`). |
| `menuModel.js`, `orderModel.js`, `orderEditModel.js`, `kasbonModel.js`, `kasbonReportModel.js`, `waitingPaymentsModel.js`, `paymentHistoryModel.js` | Model operasional katalog, pemesanan, edit pesanan, kasbon bulanan, waiting payments, dan riwayat pembayaran. |
| `whatsappConfig.js`, `paymentInfo.js`, `cartModel.js`, `dateModel.js`, `identityModel.js`, `initialData.js` | Tautan WhatsApp pribadi (`https://wa.me/6285181700991`), formatter caption 4 baris, rekening BCA, tanggal WIB (`Asia/Jakarta`), dan helper Rupiah. |

### 2.3 Lapisan Presenters (`app/presenters/`)
| Hook Presenter | Tanggung Jawab |
| --- | --- |
| `useCustomerAuthPresenter.js` | Pemeriksaan sesi awal, penangkap hash `#access_token` recovery/signup pada `/`, auto-refresh token, simpan profil + toast konfirmasi, dan logout. |
| `useCateringPresenter.js` | Koordinator utama katalog, filter admin, polling, dan integrasi seluruh sub-presenter. |
| `useCustomerOrderPresenter.js` | Keranjang, atribusi item dari rekomendasi (`recommendationMeta`), form checkout berbasis profil terverifikasi, dan `paymentToken` 64-hex. |
| `useOrderSchedulePresenter.js`, `usePendingPaymentPresenter.js`, `useOrderEditorPresenter.js`, `useKasbonPresenter.js`, `useWaitingPaymentsPresenter.js`, `usePaymentHistoryPresenter.js` | State jadwal hari WIB, polling pembayaran Cash, editor pesanan, matriks kasbon, waiting payments, dan riwayat pembayaran. |

### 2.4 Lapisan Views (`app/views/` & `app/views/admin/`)
- **Autentikasi & Pelanggan**: `CustomerAuthView`, `ServerHandTicketStage`, `CustomerProfileModalView` (termasuk kartu *Akses Login & Tautan Akun*), `OgiToastBanner` (toast burgundy terpadu), `CustomerOrderHistoryView`, `RecommendationsSectionView`, `CateringView`, `HeaderView`, `TabletopBackdrop`, `WelcomeIntro`, `CulinaryHeroView`, `OrderModeView`, `MenuCatalogView`, `CartFloatingBarView`, `CheckoutModalView`, `SuccessModalView`, `PendingPaymentModal`, `WhatsappPaymentConfirmation`, `BankAccountDetails`.
- **Admin (`/ogi` Standalone)**: `AdminLoginView` (desain *Karcis Pengelola `OGI-ADM`* di atas meja makan tanpa buku menu), `AdminModalView` (6 tab: `AdminScheduleView`, `AdminOrdersView`, `AdminWaitingPaymentsView`, `AdminKasbonView`, `AdminPaymentHistoryView`, **`AdminMlInsightsView`** responsif desktop/mobile), `AdminOrderEditor`, `AdminCustomerNameModal`, `AdminAddMenuView`, `AdminEditMenuView`.

---

## 3. Arsitektur Backend (`backend/`)

Backend ditulis dalam **Rust** menggunakan **Axum 0.7**, **Tokio**, dan **Reqwest** (`native-tls`).

### 3.1 Struktur Modul (`backend/src/`)
| File | Peran |
| --- | --- |
| `main.rs` & `lib.rs` | Bootstrap `.env`, inisialisasi `Db`, `AuthConfig`, `CustomerAuthConfig`, `WhatsappConfig`, dan ekspor library untuk integration tests. |
| `server.rs` | Definisi `AppState`, extractor `RequireAdmin`, `RequireCustomer`, `OptionalCustomer`, seluruh route Axum, CORS, dan body limit (`1 MiB`). |
| `customer_auth.rs` | Verifikasi Bearer JWT pelanggan ke Supabase `/auth/v1/user` (ekstraksi `providers`, `has_google`, `has_password`, `has_real_email`), pembuatan akun cepat tanpa email via Supabase Admin API (`admin_create_username_user` dengan placeholder `@noemail.ogiresto.local` + `email_confirm: true`), upgrade email pasca Google linking (`admin_upgrade_placeholder_email`), proxy signup/login, serta pemetaan pesan error bahasa Indonesia. |
| `customers.rs` | Daftar 11 divisi resmi (`DEFAULT_DIVISIONS`), validasi input profil & format `username`, default perusahaan `PT BMT`, dan inferensi otomatis `change_type` (`initial` / `correction` / `transfer`). |
| `ml_store.rs` | Penyajian hasil rekomendasi aktif (`filter_and_hydrate_ml_recommendations`) dengan filter ketersediaan hari real-time & eksklusi `Alat Makan`, fallback *Popularity Baseline* live, validasi/deduplikasi event rekomendasi, serta agregasi analitik ML admin. |
| `auth.rs` | Token Bearer admin HMAC-SHA256 stateless (24 jam) dengan perbandingan *constant-time* (`subtle`). |
| `db.rs` | Abstraksi dual-mode: `SupabaseClient` (PostgREST + RPC) dan fallback lokal `data/store.json` (`tokio::sync::Mutex`), termasuk sinkronisasi otomatis email/provider pada `get_or_create_customer`, `get_customer_history_bundle`, `find_customer_by_username`, dan `upsert_initial_customer_on_signup`. |
| `order_editing.rs`, `order_grouping.rs`, `kasbon.rs`, `waiting_payments.rs`, `payment_history.rs`, `identity.rs`, `csv_util.rs`, `whatsapp_webhook.rs`, `seed_data.rs`, `error.rs` | Logika domain operasional katering, edit ber-`revision`, kasbon bulanan, ekspor CSV aman, dan penanganan error terstruktur. |

---

## 4. Alur Komunikasi Utama

### 4.1 Alur Autentikasi Pelanggan (Google PKCE & Username Login)

```mermaid
sequenceDiagram
    autonumber
    participant B as Browser (FE Static)
    participant S as Supabase Auth
    participant G as Google OAuth
    participant API as Backend Rust
    participant DB as PostgreSQL

    alt Login dengan Google (PKCE S256)
        B->>B: Buat code_verifier + SHA-256 code_challenge
        B->>S: Redirect /auth/v1/authorize?provider=google&redirect_to=/auth/callback/
        S->>G: OAuth consent screen
        G-->>S: Callback /auth/v1/callback
        S-->>B: Redirect /auth/callback/?code=...
        B->>S: POST /auth/v1/token?grant_type=pkce (dedup Strict Mode)
        S-->>B: { access_token, refresh_token }
    else Login dengan Email / Username + Password
        B->>API: POST /api/customer/auth/login { identifier, password }
        opt identifier bukan email
            API->>DB: find_customer_by_username(identifier) -> email
        end
        API->>S: POST /auth/v1/token?grant_type=password
        S-->>API: { access_token, refresh_token }
        API-->>B: 200 OK { session }
    end

    B->>API: GET /api/customer/me (Bearer access_token)
    API->>S: GET /auth/v1/user (verifikasi JWT + email_confirmed_at)
    API->>DB: get_or_create_customer(auth_user_id) + list divisions
    API-->>B: { customer, profile_completed, divisions }
```

### 4.2 Alur Checkout Terverifikasi & Pembayaran Chat Pribadi WhatsApp

```mermaid
sequenceDiagram
    autonumber
    participant C as Browser Pelanggan (FE)
    participant API as Backend Rust (BE)
    participant DB as Supabase PostgreSQL
    participant WA as Chat Pribadi WA & whatsapp-bot

    C->>API: POST /api/orders (Bearer JWT, paymentMethod="Cash", paymentToken=64-hex)
    API->>API: Verifikasi JWT -> ambil identitas profil + tolak spoofing customer_id (403)
    API->>DB: Harga ulang item dari tabel menus + RPC create_waiting_order(order, token_hash)
    DB-->>API: Row waiting_payments (status="waiting", customer_id terisi)
    API-->>C: 201 Created { order, payment_status: "waiting" }

    Note over API,DB: Bila toggle admin waiting_payment_auto_confirm = true (tanpa Bot WA),<br/>backend langsung memanggil settle_waiting_order("pay", "auto-confirm")<br/>sehingga respons langsung payment_status: "paid" dan tercatat di orders.
    Note over WA: Bila mode default (false), pelanggan kirim foto transfer + caption 4 baris "/bayar" ke +62 851-8170-0991
    WA->>WA: Parse 4 baris & simpan ke antrean lokal terenkripsi (.state/runtime.enc)
    WA->>DB: RPC record_payment_and_settle_waiting(record)
    DB->>DB: Transaksi atomik: insert history_payments; jika tepat 1 waiting cocok -> pindah ke orders (paid)
    DB-->>WA: { settled_orders, ambiguous_match }

    C->>API: POST /api/orders/payment-status { orderNumber, token }
    API-->>C: 200 OK { status: "paid" }
```

### 4.3 Daftar Lengkap Endpoint REST API (`backend/src/server.rs`)

#### Publik, Autentikasi Pelanggan, & Rekomendasi
| Method | Endpoint | Auth | Fungsi |
| --- | --- | --- | --- |
| `GET` | `/api/health` | Publik | Health check server (`{ status: "ok", timestamp }`). |
| `GET` | `/api/days` | Publik | Daftar hari Senin–Minggu & hari aktif WIB. |
| `GET` | `/api/menu?day=<Hari>` | Publik | Katalog menu aktif sesuai jadwal hari terpilih. |
| `GET` | `/api/divisions` | Publik | Daftar divisi terkelola untuk form profil. |
| `POST` | `/api/customer/auth/register` | Publik | Daftar akun (Nama Lengkap, Username unik, Password, Email opsional) — langsung aktif tanpa email SMTP bila email kosong. |
| `POST` | `/api/customer/auth/login` | Publik | Login dengan Email atau Nama Pengguna + Password. |
| `GET` | `/api/customer/me` | Customer JWT | Ambil/sinkronkan profil pelanggan, upgrade email Google pasca linking, status `has_google`/`has_password`, dan 11 divisi resmi. |
| `PUT` | `/api/customer/profile` | Customer JWT | Simpan perubahan profil & username + catat audit log. |
| `GET` | `/api/customer/orders` | Customer JWT | Bundel riwayat milik sendiri: `orders`, `waiting_payments`, dan `kasbon_payments`. |
| `POST` | `/api/orders` | Customer JWT* | Submit pesanan (*wajib JWT saat `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true`). |
| `POST` | `/api/orders/payment-status` | Capability Token | Cek status pembayaran Cash (`waiting` / `paid` / `deleted`), `Cache-Control: no-store`. |
| `GET` | `/api/recommendations?day=<Hari>&limit=6` | Opsional JWT | Rekomendasi menu aktif sesuai hari dengan fallback populer live. |
| `POST` | `/api/recommendations/events` | Opsional JWT | Catat event rekomendasi (`impression`, `click`, `add_to_cart`) ter-deduplikasi `event_id`. |
| `POST` | `/api/auth/login` & `/api/admin/login` | Publik | Login portal admin `/ogi` (token HMAC-SHA256 24 jam). |
| `GET`/`POST` | `/api/webhooks/whatsapp` | Verify / HMAC | Webhook opsional Meta WhatsApp Cloud API. |

#### Portal Admin (Wajib Header `Authorization: Bearer <admin_token>`)
| Method | Endpoint | Fungsi |
| --- | --- | --- |
| `GET` | `/api/admin/session` | Validasi sesi token admin aktif. |
| `GET/POST/PUT/DELETE` | `/api/admin/menus`, `/api/admin/menus/:id`, `/api/admin/menus/schedules` | Kelola master menu & jadwal ketersediaan harian. |
| `GET/PUT/PATCH/DELETE` | `/api/admin/orders`, `/api/admin/orders/:orderNumber/edit`, `/items`, `/customer`, `/:orderNumber`, `/export-csv` | Riwayat pesanan, edit item/nama ber-`revision`, hapus pesanan atomik + sinkron Kasbon Bulanan, ringkasan, dan ekspor CSV aman. |
| `GET/PUT/POST/DELETE` | `/api/admin/waiting-payments`, `/settings`, `/:orderNumber/pay`, `/:orderNumber` | Daftar menunggu bayar, toggle konfirmasi otomatis Cash/Transfer (default `false` = manual/Bot WA, `true` = otomatis langsung lunas), konfirmasi manual, dan pembatalan. |
| `GET/PUT/PATCH` | `/api/admin/kasbon`, `/payments`, `/customer`, `/export-csv` | Matriks kasbon bulanan, toggle pelunasan, edit nama periode, dan CSV. |
| `GET/POST/PUT/DELETE` | `/api/admin/history-payments`, `/:id` | CRUD riwayat pembayaran (manual/WhatsApp) dengan *soft delete*. |
| `GET/POST` | `/api/admin/divisions` | Kelola daftar divisi resmi pelanggan. |
| `GET/POST` | `/api/admin/legacy-mappings` | Tinjau dan petakan transaksi historis lama tanpa `customer_id` secara tertelusuri. |
| `GET` | `/api/admin/ml/segments` | Ringkasan segmen RFM K-Means, karakteristik cluster, dan daftar pelanggan terfilter. |
| `GET` | `/api/admin/ml/recommendations` | Performa model vs baseline, funnel event interaksi, dan minat menu per segmen. |

---

## 5. Struktur Data Lengkap (`migrations/001`–`016`)

### 5.1 Diagram Relasi Tabel PostgreSQL (Supabase)

```mermaid
erDiagram
    customers ||--o{ customer_profile_audit_logs : "jejak perubahan profil"
    customers ||--o{ customer_legacy_mappings : "pemetaan historis"
    customers |o--o{ orders : "customer_id nullable"
    customers |o--o{ waiting_payments : "customer_id nullable"
    customers |o--o{ history_payments : "customer_id nullable"
    customers |o--o{ kasbon_payments : "customer_id nullable"
    customers ||--o{ ml_customer_segments : "segmen RFM"
    customers ||--o{ ml_customer_recommendations : "skor rekomendasi"
    menus ||--o{ menu_schedules : "jadwal harian"
    menus ||--o{ ml_customer_recommendations : "menu direkomendasikan"
    ml_model_runs ||--o{ ml_customer_segments : "versi model RFM"
    ml_model_runs ||--o{ ml_customer_recommendations : "versi model rec"
    orders ||--o{ order_item_changes : "audit edit item"
    orders |o--o| order_payment_status : "referensi order_id"
    history_payments |o--o| order_payment_status : "referensi history_payment_id"

    customers {
        uuid id PK
        uuid auth_user_id UK
        varchar email UK
        varchar username UK
        varchar full_name
        varchar company
        varchar division
        varchar default_location
        boolean profile_completed
        timestamptz created_at
        timestamptz updated_at
    }

    divisions {
        bigserial id PK
        varchar name UK
        boolean is_active
    }

    ml_model_runs {
        uuid id PK
        varchar model_type
        varchar model_version
        varchar status
        boolean is_active
        boolean is_synthetic
        date cutoff_date
        jsonb metrics
        timestamptz trained_at
    }

    ml_customer_segments {
        bigserial id PK
        uuid run_id FK
        uuid customer_id FK
        integer cluster_id
        varchar segment_label
        integer recency_days
        integer frequency_orders
        bigint monetary_total
    }

    ml_customer_recommendations {
        bigserial id PK
        uuid run_id FK
        uuid customer_id FK
        varchar menu_id FK
        integer rank
        double score
        varchar source
        text reason_text
    }

    ml_recommendation_events {
        bigserial id PK
        varchar event_id UK
        uuid customer_id
        varchar menu_id
        varchar event_type
        varchar request_id
        varchar model_version
        varchar source
        timestamptz occurred_at
    }
```

### 5.2 Ringkasan Migrasi Tambahan v6 (`009`–`016`)
1. **`009_customers_auth_profiles.sql`**: membuat `public.customers` (`id` UUID, `auth_user_id` unik ke `auth.users`, `company` default `'PT BMT'`, `division`, `profile_completed`), `public.divisions` (divisi terkelola), dan `public.customer_profile_history`.
2. **`010_customer_identity_links.sql`**: menambahkan kolom `customer_id UUID` nullable pada `orders`, `waiting_payments`, `history_payments`, dan `kasbon_payments`; membuat `public.customer_legacy_mappings`; serta memperbarui trigger/RPC (`enforce_cash_waiting_transition`, `create_waiting_order`, `settle_waiting_order`, `record_payment_and_settle_waiting`) agar meneruskan `customer_id` secara atomik dan menandai pencocokan waiting payment yang ambigu (`needs_admin_review`).
3. **`011_ml_pipeline_tables.sql`**: membuat tabel batch ML (`ml_model_runs`, `ml_customer_segments`, `ml_customer_recommendations`, `ml_recommendation_events`) dengan RLS terkunci khusus `service_role` dan indeks untuk pembacaan cepat backend Rust.
4. **`012_customer_username.sql`**: menambahkan kolom `username VARCHAR(60)` pada `public.customers` beserta indeks unik *case-insensitive* `uq_customers_username_lower` (`LOWER(BTRIM(username))`) untuk dukungan login menggunakan nama pengguna.
5. **`013_customer_security_and_attribution.sql`**: menambahkan RPC atomik pembaruan profil + audit (`update_customer_profile_with_history`) dan pemetaan legacy, isolasi riwayat kasbon ketat berdasarkan `customer_id`, serta tabel `ml_order_attributions` + trigger `purchase_verified` yang terverifikasi.
6. **`014_divisions_official_list.sql`**: menetapkan tepat **11 divisi resmi aktif** (`ME`, `Production`, `PMC`, `PE`, `Quality`, `HR`, `BPM`, `COTG`, `Minos`, `Logistic`, `Finance`) secara non-destruktif & idempoten (`is_active = FALSE` untuk divisi di luar daftar resmi tanpa menyentuh transaksi historis).
7. **`015_admin_delete_order.sql`**: menambahkan RPC atomik `delete_order_and_sync_kasbon(p_order_number, p_actor)` (khusus `service_role`) dengan *advisory lock* per periode karyawan untuk menghapus `order_item_changes` (`ON DELETE RESTRICT`), atribusi/event `purchase` ML terkait, baris `orders`, serta otomatis memperbarui atau menghapus `kasbon_payments` bila pesanan berstatus `Kasbon`.
8. **`016_app_settings_waiting_auto.sql`**: menambahkan tabel key-value `public.app_settings` (RLS khusus `service_role`) dengan nilai awal `waiting_payment_auto_confirm = {"enabled": false}`. Ketika admin mengaktifkannya (`true`) lewat `PUT /api/admin/waiting-payments/settings`, backend langsung melunasi pesanan `waiting_payments` yang sedang menunggu dan otomatis memanggil `settle_waiting_order(..., 'pay', 'auto-confirm')` pada setiap pesanan Cash/Transfer baru agar langsung masuk ke `orders` tanpa bergantung pada Bot WhatsApp (tetap mematuhi trigger `enforce_cash_waiting_transition` serta fallback aman ke state in-memory bila migrasi belum dijalankan).

### 5.3 Kunci Identitas & Konsistensi Lintas Komponen
- **`customer_id` (UUID)**: kunci permanen untuk seluruh transaksi baru, isolasi riwayat pelanggan, segmentasi RFM, dan rekomendasi personal.
- **`employee_key` (SHA-256 64-hex)**: dipertahankan konsisten di Rust (`src/kasbon.rs`), SQL, dan JS untuk kompatibilitas penuh kasbon bulanan & data historis tanpa `customer_id`:
  ```text
  employee_key = SHA-256( JSON.stringify([ lower(trim(user_name)), lower(trim(normalize_company(company))), lower(trim(division)) ]) )
  ```
- **Mode Penyimpanan Lokal (`backend/data/store.json`)**: otomatis dipakai untuk development/test offline bila `SUPABASE_URL` kosong; menyimpan seluruh koleksi operasional, `customers`, `divisions`, `ml_model_runs`, `ml_customer_segments`, `ml_customer_recommendations`, dan `ml_recommendation_events`.


## Perbaikan kepemilikan dan analytics (migrasi 013)

Riwayat kasbon pelanggan hanya dibaca berdasarkan customer_id; nama profil bukan otorisasi. Backend memberi kasbon_is_paid per order menggunakan key identitas snapshot dan periode. Pemetaan legacy serta penyimpanan profil/audit memakai RPC atomik yang hanya dapat dijalankan service_role.

Atribusi rekomendasi disimpan pada ml_order_attributions setelah diverifikasi terhadap impression dan item pesanan. Trigger AFTER INSERT orders menerbitkan purchase_verified untuk Kasbon sah maupun Cash yang diselesaikan lewat RPC admin/Baileys. Kegagalan analytics tidak membatalkan pembayaran; operator dapat menjalankan emit_order_purchase_events untuk atribusi tersimpan. Event purchase klien ditolak dan purchase legacy tidak masuk metrik terverifikasi. Lihat tests/postgres_regression.py untuk uji PostgreSQL terisolasi.
