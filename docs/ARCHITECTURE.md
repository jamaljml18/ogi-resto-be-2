# Dokumentasi Arsitektur, Komunikasi, & Struktur Data Ogi Resto

Dokumen ini menjelaskan arsitektur teknis menyeluruh sistem katering **Ogi Resto** yang terdiri atas tiga komponen sejajar:

- **`frontend/`** — Aplikasi web pelanggan & portal admin berbasis **Next.js 16.5 (App Router) + React 19**.
- **`backend/`** — Server HTTP REST API berbasis **Rust (Axum 0.7 + Tokio + Reqwest)**.
- **`whatsapp-bot/`** — Worker independen berbasis **Node.js 22+ & Baileys** untuk membaca laporan bukti pembayaran (`/bayar`) di grup WhatsApp.

---

## 1. Gambaran Arsitektur Sistem Menyeluruh

Browser pelanggan dan admin **tidak pernah** berkomunikasi langsung dengan Supabase maupun menyimpan `service_role` key. Seluruh permintaan web melewati Backend Rust. Sementara itu, WhatsApp Bot berjalan sebagai proses worker terpisah yang memanggil RPC PostgreSQL Supabase secara langsung menggunakan `service_role` key yang sama.

```mermaid
flowchart LR
    subgraph Client["Browser (HP / Desktop)"]
        CustUI["Halaman Pelanggan (/)"]
        AdminUI["Portal Admin (/ogi)"]
    end

    subgraph FE["Frontend (Next.js 16.5 / Static Export)"]
        Views["Views (React UI)"]
        Presenters["Presenters (React Hooks)"]
        Models["Models (apiClient & Domain)"]
        Views <--> Presenters
        Presenters <--> Models
    end

    subgraph BE["Backend API (Rust / Axum :5000)"]
        Router["Axum Router + CORS + Body Limit 1MB"]
        Auth["HMAC-SHA256 Bearer Auth"]
        Domain["Domain Logic (Pricing, Kasbon, Grouping, CSV, Identity)"]
        DbLayer["Db Abstraction (Supabase PostgREST / Local JSON Mutex)"]
        Router --> Auth --> Domain --> DbLayer
    end

    subgraph DB["Penyimpanan Data"]
        Supabase[("Supabase PostgreSQL\nPostgREST + RPC + RLS")]
        LocalJson[("data/store.json\n(Mode Dev Lokal)")]
    end

    subgraph WA["Otomatisasi Pembayaran WhatsApp"]
        WAGroup["Grup WhatsApp Ogi Resto"]
        WABot["whatsapp-bot (Baileys Worker)\nAntrean Terenkripsi AES-256-GCM"]
        MetaWH["Meta Cloud API Webhook (Opsional)"]
        WAGroup --> WABot
        WAGroup -.-> MetaWH
    end

    CustUI --> Views
    AdminUI --> Views
    Models -- "HTTP/JSON + Bearer Token" --> Router
    DbLayer -- "HTTPS + service_role" --> Supabase
    DbLayer -. "Fallback Dev" .-> LocalJson
    WABot -- "HTTPS RPC record_payment_and_settle_waiting" --> Supabase
    MetaWH -- "POST /api/webhooks/whatsapp\n(HMAC X-Hub-Signature-256)" --> Router
```

### Prinsip Desain Utama
1. **Otoritas Harga & Status di Server**: Total harga keranjang di browser hanya pratinjau (*preview*). Backend selalu menghitung ulang seluruh harga item berdasarkan tabel `menus` yang aktif.
2. **Fail-Closed Security**: Ketika `SUPABASE_URL` terkonfigurasi, backend menolak memakai key publik (`anon` / `sb_publishable_`) dan wajib memakai `service_role` / secret key. Di lingkungan `VERCEL`, fallback `data/store.json` otomatis dinonaktifkan.
3. **Pemisahan Alur Pembayaran**:
   - **Kasbon** → masuk langsung ke `orders` dan otomatis terhitung dalam **Kasbon Bulanan**.
   - **Cash / Transfer** → masuk terlebih dahulu ke `waiting_payments` sampai dikonfirmasi oleh laporan `/bayar` di grup WhatsApp atau tombol **Bayar** di portal admin, lalu dipindahkan secara atomik ke `orders`.
4. **Normalisasi Identitas**: Pencocokan identitas (`user_name`, `company`, `division`) bersifat *case-insensitive* dan mengabaikan spasi berlebih. Nama perusahaan `PT BMT` beserta variasi ejaan `PT Bright Mobile Telecommunication(s)` diseragamkan otomatis menjadi **`PT BMT`**.

---

## 2. Arsitektur Frontend (`frontend/`)

Frontend menerapkan pola **MVP (Model–View–Presenter)** di dalam `app/` agar logika jaringan, perhitungan bisnis, dan state terpisah bersih dari komponen tampilan.

### 2.1 Entry Points & Rendering
- `app/layout.js` — Root layout, metadata, favicon (`public/favicon.svg`), dan font editorial (`Playfair Display`, `Plus Jakarta Sans`, `Outfit`).
- `app/page.js` — Halaman utama pelanggan (termasuk pembuka `WelcomeIntro`, pemilihan hari, katalog menu, keranjang mengambang, checkout, dan pelacakan pembayaran).
- `app/ogi/page.js` — Pintu masuk portal admin (membuka autentikasi & workspace admin 5 tab tanpa menampilkan `WelcomeIntro` atau popup pending pelanggan).
- **Mode Deployment**:
  - **Development** (`next dev`): meneruskan `/api/*` ke `http://localhost:5000/api/*` via rewrite.
  - **Production / Static Export** (`next build` → `out/`): menghasilkan situs statis siap unggah ke Netlify atau Vercel dengan `NEXT_PUBLIC_API_URL` mengarah ke URL backend publik.

### 2.2 Lapisan Models (`app/models/`)
| File | Tanggung Jawab |
| --- | --- |
| `apiClient.js` | Wrapper `fetch` terpusat (`apiRequest`, `queryString`, `downloadCsv`), menyuntikkan header `Authorization: Bearer <token>`, menangani error JSON dan ekspor blob CSV. |
| `authModel.js` | Login admin (`POST /auth/login`), validasi sesi (`GET /admin/session`), penyimpanan token di `localStorage`. |
| `menuModel.js` | Pengambilan katalog harian publik (`GET /menu?day=...`) dan CRUD master menu + jadwal mingguan admin. |
| `orderModel.js` | Submit pesanan (`POST /orders`), polling status pembayaran (`POST /orders/payment-status`), riwayat pesanan admin, edit menu (`PUT .../items`), edit nama pelanggan (`PATCH .../customer`), serta unduh CSV pesanan & kasbon. |
| `orderEditModel.js` | Pemetaan item pesanan lama ke katalog aktif dan perhitungan preview subtotal/total sebelum disimpan. |
| `kasbonModel.js` & `kasbonReportModel.js` | Laporan kasbon bulanan (`GET /admin/kasbon`), toggle pelunasan (`PUT /admin/kasbon/payments`), edit nama karyawan per periode (`PATCH /admin/kasbon/customer`), dan pembentuk matriks harian UI. |
| `waitingPaymentsModel.js` | Daftar pesanan menunggu bayar (`GET /admin/waiting-payments`), konfirmasi bayar manual, dan hapus/batalkan. |
| `paymentHistoryModel.js` | CRUD catatan riwayat pembayaran (`GET/POST/PUT/DELETE /admin/history-payments`). |
| `cartModel.js` | Perhitungan keranjang, jumlah porsi, dan subtotal preview. |
| `identityModel.js` | Kunci identitas harian (`orderDailyIdentity`) dan normalisasi daftar perusahaan/divisi unik. |
| `dateModel.js` | Utilitas tanggal zona waktu `Asia/Jakarta` (WIB) yang aman untuk *hydration* static export. |
| `initialData.js`, `paymentInfo.js`, `whatsappConfig.js` | Format Rupiah, daftar hari/kategori/preset, info rekening BCA (`0690595664` A/n Ogi Nur Saputra), dan URL grup WhatsApp pelanggan. |

### 2.3 Lapisan Presenters (`app/presenters/`)
| Hook Presenter | Tanggung Jawab |
| --- | --- |
| `useCateringPresenter.js` | Koordinator utama: memuat katalog menu, sesi admin, filter pesanan, polling otomatis tab **Pesanan & CSV** setiap 5 detik, dan menggabungkan semua sub-presenter. |
| `useOrderSchedulePresenter.js` | Mengelola mode hari (*Hari Ini* / *Besok* / *Pilih Tanggal*) mengikuti jam WIB secara live. |
| `useCustomerOrderPresenter.js` | Mengelola keranjang, form checkout, generasi `paymentToken` 64-hex untuk idempotensi Cash, dan modal struk sukses. |
| `usePendingPaymentPresenter.js` | Memulihkan status menunggu bayar dari `localStorage` (`ogi_waiting_payment`) dan menjalankan polling serial ke `POST /orders/payment-status`. |
| `useOrderEditorPresenter.js` | Mengelola modal edit pesanan (nama pelanggan dan/atau menu), penjaga *double-save*, deteksi konflik `revision`, dan pengabaian respons sesi lama. |
| `useKasbonPresenter.js` | Mengelola filter periode/perusahaan/divisi kasbon, toggle pelunasan, serta modal edit nama karyawan per periode (sekaligus me-refresh Riwayat Pesanan). |
| `useWaitingPaymentsPresenter.js` | Mengelola pagination daftar menunggu bayar serta konfirmasi bayar/hapus oleh admin. |
| `usePaymentHistoryPresenter.js` | Mengelola form tambah/edit, modal edit nama cepat di tabel, soft delete, dan filter draft/terapan. |

### 2.4 Lapisan Views (`app/views/` & `app/views/admin/`)
- **Pelanggan**: `WelcomeIntro`, `HeaderView`, `CulinaryHeroView`, `OrderModeView`, `MenuCatalogView`, `MenuCategoryIcon`, `CartFloatingBarView`, `CheckoutModalView`, `SuccessModalView`, `PendingPaymentModal`, `BankAccountDetails`, `WhatsappPaymentConfirmation`.
- **Admin**: `AdminLoginView`, `AdminModalView` (5 tab: `AdminScheduleView`, `AdminOrdersView`, `AdminWaitingPaymentsView`, `AdminKasbonView`, `AdminPaymentHistoryView`), `AdminOrderEditor`, `AdminCustomerNameModal`, `AdminAddMenuView`, `AdminEditMenuView`, `AdminTableViewport`, `PaymentHistoryFilters`.

---

## 3. Arsitektur Backend (`backend/`)

Backend ditulis dalam **Rust** menggunakan **Axum 0.7** di atas runtime asinkron **Tokio** dengan HTTP client **Reqwest** (`native-tls`) untuk mengakses Supabase PostgREST & RPC.

### 3.1 Struktur Modul (`backend/src/`)
| File | Peran |
| --- | --- |
| `main.rs` | Entry point: membaca `.env` via `dotenvy`, menginisialisasi `Db`, `AuthConfig`, `WhatsappConfig`, dan menjalankan TCP listener (default `0.0.0.0:5000`). |
| `lib.rs` | Mendeklarasikan ekspor seluruh modul library agar dapat digunakan oleh `main.rs` dan integration test `tests/api_integration.rs`. |
| `server.rs` | Definisi `AppState`, extractor `RequireAdmin`, seluruh route Axum, handler HTTP, CORS, dan body limit (`1 MiB`). |
| `auth.rs` | Generasi dan verifikasi stateless token HMAC-SHA256 (`base64url(payload).base64url(sig)`, kedaluwarsa 24 jam), perbandingan *constant-time* menggunakan `subtle`. |
| `db.rs` | Lapisan akses data dual-mode: `SupabaseClient` (PostgREST GET/POST/PATCH/DELETE + RPC) dan fallback lokal `data/store.json` yang diproteksi `tokio::sync::Mutex`. |
| `order_editing.rs` | Validasi payload edit item & nama pelanggan, *server-side re-pricing*, serta pemetaan kode error PostgreSQL RPC menjadi pesan HTTP ramah pengguna. |
| `order_grouping.rs` | Menggabungkan beberapa pesanan milik pemesan yang sama pada tanggal pengantaran yang sama untuk mode **Ringkas per Pemesan** dan CSV ringkasan. |
| `kasbon.rs` | Perhitungan `employee_key` (SHA-256), validasi rentang bulan/tahun (`period_bounds`), serta agregasi matriks kasbon harian & total tagihan. |
| `waiting_payments.rs` | Validasi referensi nomor pesanan, hashing `paymentToken` (SHA-256), serta logika perpindahan atomik lokal antara `waiting_payments`, `orders`, `history_payments`, dan `order_payment_status`. |
| `payment_history.rs` | Parser caption `/bayar` 4 baris, validasi input manual, filter pencarian, dan kalkulasi tanggal WIB (`UTC+7`). |
| `identity.rs` | Normalisasi nama perusahaan (`PT BMT`), *case-insensitive trim* (`identity_part`), dan generator pola regex literal aman (`exact_identity_pattern`) untuk filter PostgREST. |
| `csv_util.rs` | Generator file CSV ber-BOM UTF-8 (`\u{FEFF}`) dengan pemisah `;` dan proteksi **CSV Injection** (menambahkan prefiks `'` untuk nilai berawalan `=`, `+`, `-`, `@`, `\t`, `\r`). |
| `whatsapp_webhook.rs` | Verifikasi webhook Meta Cloud API (`GET` challenge & `POST` HMAC `X-Hub-Signature-256`) untuk pemrosesan caption `/bayar` opsional via Cloud API. |
| `seed_data.rs` | 47 data master menu awal (`m-1` s/d `m-47`), daftar hari Senin–Minggu, dan fungsi pengurutan menu natural. |
| `error.rs` | Tipe error terstruktur `ApiError` & `PgError` dengan respons JSON seragam `{ "error": "..." }`. |

---

## 4. Cara Komunikasi FE, BE, Database, & WhatsApp Bot

### 4.1 Alur Pemesanan Cash/Transfer & Pelunasan Otomatis WhatsApp

```mermaid
sequenceDiagram
    autonumber
    participant C as Browser Pelanggan (FE)
    participant API as Backend Rust (BE)
    participant DB as Supabase PostgreSQL
    participant WA as Grup WA & whatsapp-bot

    C->>API: POST /api/orders (paymentMethod="Cash", paymentToken=64-hex)
    API->>DB: Harga ulang item dari tabel menus
    API->>DB: RPC create_waiting_order(order, token_hash)
    DB-->>API: Row waiting_payments (status="waiting")
    API-->>C: 201 Created { order, payment_status: "waiting" }
    C->>C: Simpan { orderNumber, token } di localStorage (ogi_waiting_payment)

    loop Polling serial tiap beberapa detik
        C->>API: POST /api/orders/payment-status { orderNumber, token }
        API->>DB: Cek order_payment_status via SHA-256(token)
        API-->>C: 200 OK (Cache-Control: no-store) { status: "waiting" }
    end

    Note over WA: Pelanggan kirim foto transfer + caption 4 baris "/bayar"
    WA->>WA: Parse & simpan ke antrean lokal terenkripsi (.state)
    WA->>DB: RPC record_payment_and_settle_waiting(record)
    DB->>DB: Transaksi atomik: insert history_payments + pindah waiting -> orders + status="paid"
    DB-->>WA: { settled: true, order_number }

    C->>API: POST /api/orders/payment-status { orderNumber, token }
    API-->>C: 200 OK { status: "paid" }
    C->>C: Hapus ogi_waiting_payment & tampilkan konfirmasi lunas
```

### 4.2 Alur Edit Pesanan & Sinkronisasi Antar Tab Admin

```mermaid
sequenceDiagram
    autonumber
    participant A as Portal Admin (FE)
    participant API as Backend Rust (BE)
    participant DB as Supabase PostgreSQL

    Note over A: 1. Edit 1 Pesanan (Tab Riwayat Pesanan & CSV)
    A->>API: GET /api/admin/orders/:orderNumber/edit (Bearer)
    API->>DB: Ambil snapshot order (termasuk revision) + katalog menus aktif
    API-->>A: { order, menus } (Cache-Control: no-store)

    alt Hanya ubah nama pelanggan
        A->>API: PATCH /api/admin/orders/:orderNumber/customer { revision, userName }
        API->>DB: Cek kasbon_payments is_paid (nama lama & baru)
        API->>DB: PATCH orders WHERE order_number & revision (trigger naikkan revision+1)
    else Ubah menu (atau menu + nama sekaligus)
        A->>API: PUT /api/admin/orders/:orderNumber/items { revision, items, userName? }
        API->>DB: RPC edit_order_items (lock kasbon + lock menus + catat order_item_changes)
    end
    API-->>A: 200 OK { success: true, order }
    A->>A: Refresh Riwayat Pesanan (CSV otomatis ikut) & refresh Kasbon Bulanan

    Note over A: 2. Edit Nama Karyawan per Periode (Tab Kasbon Bulanan)
    A->>API: PATCH /api/admin/kasbon/customer { month, year, employeeKey, userName }
    API->>DB: Cek kasbon_payments is_paid (lama & baru) -> PATCH semua orders periode tsb
    API-->>A: 200 OK { success: true, updatedCount, userName, employeeKey }
    A->>A: Refresh Kasbon Bulanan & Riwayat Pesanan
```

#### Keterhubungan Data Antar Tab Admin
- **Riwayat Pesanan & Laporan CSV ↔ Kasbon Bulanan**: **Terhubung langsung** karena keduanya membaca sumber kebenaran (*source of truth*) yang sama, yaitu tabel `public.orders`.
- **Riwayat Pembayaran**: **Terpisah** pada tabel `public.history_payments` (mencatat bukti transfer WhatsApp/manual per tanggal bayar). Mengedit nama di Riwayat Pembayaran tidak mengubah `orders` atau `kasbon_payments`.

### 4.3 Daftar Lengkap Endpoint REST API (`backend/src/server.rs`)

#### Publik & Autentikasi
| Method | Endpoint | Auth | Fungsi |
| --- | --- | --- | --- |
| `GET` | `/api/health` | Publik | Health check server (`{ status: "ok", timestamp }`). |
| `GET` | `/api/days` | Publik | Daftar hari (Senin–Minggu) & hari aktif saat ini dalam WIB. |
| `GET` | `/api/menu?day=<Hari>` | Publik | Katalog menu aktif & tersedia untuk hari terpilih. |
| `POST` | `/api/orders` | Publik | Submit pesanan baru (re-price server-side; `Kasbon` → `orders`, `Cash` → `waiting_payments`). |
| `POST` | `/api/orders/payment-status` | Capability Token | Cek status pembayaran pesanan Cash (`waiting` / `paid` / `deleted`) dengan `Cache-Control: no-store`. |
| `POST` | `/api/auth/login` & `/api/admin/login` | Publik | Login admin, mengembalikan token Bearer HMAC-SHA256 (berlaku 24 jam). |
| `GET` | `/api/webhooks/whatsapp` | Verify Token | Verifikasi challenge Meta WhatsApp Cloud API (opsional). |
| `POST` | `/api/webhooks/whatsapp` | HMAC Signature | Menerima event gambar + caption `/bayar` dari Meta Cloud API (opsional). |

#### Portal Admin (Wajib Header `Authorization: Bearer <token>`)
| Method | Endpoint | Fungsi |
| --- | --- | --- |
| `GET` | `/api/admin/session` | Validasi sesi token admin aktif. |
| `GET` | `/api/admin/menus` | Ambil seluruh master menu aktif beserta peta jadwal Senin–Minggu. |
| `POST` | `/api/admin/menus` | Tambah menu baru beserta jadwal ketersediaannya. |
| `PUT` | `/api/admin/menus/:id` | Ubah nama, harga, kategori, dan/atau jadwal menu. |
| `DELETE` | `/api/admin/menus/:id` | Hapus / nonaktifkan menu. |
| `PUT` | `/api/admin/menus/schedules` & `/api/admin/schedules` | Simpan perubahan massal jadwal ketersediaan harian. |
| `GET` | `/api/admin/orders` | Riwayat pesanan dengan filter (`search`, `company`, `division`, `location`, `day`, `date`, `startDate`, `endDate`, `month`, `year`) + `summary` + `groupedOrders`. |
| `GET` | `/api/admin/orders/export-csv` | Ekspor CSV pesanan sesuai filter aktif (`groupBy=customer_day` untuk mode ringkasan). |
| `GET` | `/api/admin/orders/:orderNumber/edit` | Ambil snapshot pesanan (`revision` terbaru) dan katalog menu aktif untuk editor. |
| `PUT` | `/api/admin/orders/:orderNumber/items` | Ganti item menu (dan opsional `userName`) dengan *optimistic locking* & *server-side pricing*. |
| `PATCH` | `/api/admin/orders/:orderNumber/customer` | Edit `user_name` pada satu pesanan dengan *optimistic locking* & proteksi Kasbon lunas. |
| `GET` | `/api/admin/waiting-payments?page=1` | Daftar pesanan Cash yang menunggu konfirmasi (50 baris/halaman). |
| `POST` | `/api/admin/waiting-payments/:orderNumber/pay` | Konfirmasi pembayaran Cash manual oleh admin (pindah ke `orders`). |
| `DELETE` | `/api/admin/waiting-payments/:orderNumber` | Batalkan/hapus pesanan yang menunggu pembayaran (`status = "deleted"`). |
| `GET` | `/api/admin/kasbon` | Matriks & rekap kasbon bulanan (`month`, `year`, `company`, `division`). |
| `PUT` | `/api/admin/kasbon/payments` | Tandai atau batalkan status lunas kasbon karyawan untuk 1 periode bulan. |
| `PATCH` | `/api/admin/kasbon/customer` | Ubah nama karyawan di seluruh pesanan pada periode bulan terpilih (proteksi Kasbon lunas). |
| `GET` | `/api/admin/kasbon/export-csv` | Ekspor CSV matriks kasbon bulanan. |
| `GET` | `/api/admin/history-payments` | Daftar catatan riwayat pembayaran (paginated + filter pencarian/perusahaan/divisi/tanggal). |
| `POST` | `/api/admin/history-payments` | Catat pembayaran manual (sekaligus otomatis menyelesaikan `waiting_payments` jika identitas cocok). |
| `PUT` | `/api/admin/history-payments/:id` | Ubah catatan riwayat pembayaran. |
| `DELETE` | `/api/admin/history-payments/:id` | *Soft delete* catatan riwayat pembayaran (`deleted_at = NOW()`). |

---

## 5. Struktur Data Lengkap

### 5.1 Diagram Relasi Tabel PostgreSQL (Supabase)

```mermaid
erDiagram
    menus ||--o{ menu_schedules : "memiliki jadwal harian"
    orders ||--o{ order_item_changes : "audit perubahan item"
    orders |o--o| order_payment_status : "referensi order_id"
    history_payments |o--o| order_payment_status : "referensi history_payment_id"

    menus {
        varchar id PK
        varchar name
        integer price
        varchar category
        boolean is_active
        timestamptz created_at
    }

    menu_schedules {
        bigserial id PK
        varchar menu_id FK
        varchar day_name
        boolean is_available
        timestamptz created_at
    }

    orders {
        bigserial id PK
        varchar order_number UK
        varchar user_name
        varchar company
        varchar division
        varchar location
        jsonb items
        integer total_price
        varchar order_day
        date order_date
        varchar payment_method
        text notes
        bigint revision
        timestamptz created_at
        timestamptz updated_at
        varchar updated_by
    }

    waiting_payments {
        bigserial id PK
        varchar order_number UK
        varchar user_name
        varchar company
        varchar division
        varchar location
        jsonb items
        integer total_price
        varchar order_day
        date order_date
        varchar payment_method
        text notes
        timestamptz created_at
    }

    order_payment_status {
        varchar order_number PK
        varchar status_token_hash UK
        varchar status
        bigint order_id FK
        bigint history_payment_id FK
        varchar processed_by
        timestamptz created_at
        timestamptz updated_at
    }

    kasbon_payments {
        bigserial id PK
        varchar employee_key
        date period_month
        varchar user_name
        varchar company
        varchar division
        bigint kasbon_amount
        boolean is_paid
        timestamptz paid_at
        timestamptz updated_at
        varchar updated_by
    }

    history_payments {
        bigserial id PK
        varchar user_name
        varchar company
        varchar division
        date payment_date
        varchar whatsapp_message_id UK
        timestamptz created_at
        timestamptz updated_at
        varchar updated_by
        timestamptz deleted_at
    }

    order_item_changes {
        bigserial id PK
        bigint order_id FK
        varchar order_number
        jsonb before_items
        jsonb after_items
        integer before_total
        integer after_total
        varchar edited_by
        timestamptz edited_at
    }
```

### 5.2 Detail Tabel, Indeks, & Keamanan RLS

Seluruh tabel mengaktifkan **Row Level Security (RLS)** dengan seluruh hak `PUBLIC`, `anon`, dan `authenticated` dicabut (`REVOKE ALL`), dan akses penuh hanya diberikan kepada `service_role`.

1. **`public.menus`**
   - Master katalog menu (`id` seperti `m-1`, `name`, `price` integer Rupiah, `category` seperti `Karbohidrat` / `Sayur` / `Lauk` / `Alat Makan`, `is_active`).
2. **`public.menu_schedules`**
   - Pemetaan ketersediaan menu per hari (`Senin`–`Minggu`).
   - Constraint: `UNIQUE (menu_id, day_name)`, `ON DELETE CASCADE` dari `menus(id)`.
3. **`public.orders`**
   - Sumber data utama untuk **Riwayat Pesanan**, **Laporan CSV**, dan perhitungan **Kasbon Bulanan**.
   - Kolom audit & konkurensi (migrasi `007`): `revision BIGINT NOT NULL DEFAULT 1`, `updated_at TIMESTAMPTZ`, `updated_by VARCHAR(255)`.
   - Trigger:
     - `canonicalize_company` (`BEFORE INSERT OR UPDATE`) → menormalkan alias `PT BMT`.
     - `enforce_cash_waiting_transition` (`BEFORE INSERT`) → mencegah insert pesanan Cash langsung tanpa melalui `waiting_payments`.
     - `bump_order_revision` (`BEFORE UPDATE`) → otomatis menaikkan `revision = OLD.revision + 1` dan memperbarui `updated_at`.
   - Indeks: `idx_orders_date`, `idx_orders_company`, `idx_orders_division`, `idx_orders_location`.
4. **`public.waiting_payments`**
   - Antrean pesanan `Cash` yang belum terkonfirmasi bayar (`CHECK (payment_method = 'Cash')`).
   - Indeks unik `uq_waiting_identity` pada `(normalize_waiting_identity(user_name), normalize_waiting_identity(company), normalize_waiting_identity(division))` — satu identitas hanya boleh memiliki 1 pesanan Cash menunggu bayar pada satu waktu.
5. **`public.order_payment_status`**
   - Menyimpan hash SHA-256 token kapabilitas (`status_token_hash`, 64-hex unik) dan status akhir (`waiting` | `paid` | `deleted`) agar pelanggan tetap bisa menerima status setelah baris `waiting_payments` dihapus/dipindahkan.
6. **`public.kasbon_payments`**
   - Catatan status pelunasan kasbon per karyawan per bulan (`period_month` selalu tanggal 1, e.g. `2026-12-01`).
   - Constraint: `UNIQUE (employee_key, period_month)` dan `CHECK ((is_paid AND paid_at IS NOT NULL) OR (NOT is_paid AND paid_at IS NULL))`.
   - Trigger `lock_kasbon_payment_amount`: mengunci periode karyawan dengan `pg_advisory_xact_lock`, menghitung ulang `kasbon_amount` dari `orders`, dan menolak `is_paid = TRUE` bila total kasbon `<= 0`.
7. **`public.history_payments`**
   - Catatan pembayaran dari WhatsApp (`/bayar`) maupun input manual admin.
   - `whatsapp_message_id` memiliki indeks unik untuk deduplikasi permanen; penghapusan memakai *soft delete* (`deleted_at`) agar replay pesan WhatsApp lama tidak pernah dicatat dua kali.
8. **`public.order_item_changes`**
   - Jejak audit permanen setiap perubahan item menu pada pesanan (`before_items`, `after_items`, `before_total`, `after_total`, `edited_by`, `edited_at`).

### 5.3 Fungsi RPC PostgreSQL (`schema.sql` & `migrations/001`–`008`)
| Fungsi RPC | Dipanggil Oleh | Peran |
| --- | --- | --- |
| `create_waiting_order(p_order, p_token_hash)` | Backend Rust | Membuat baris `waiting_payments` + `order_payment_status` secara atomik dengan dukungan *idempotent retry* bila token sama. |
| `settle_waiting_order(p_order_number, p_action, p_actor)` | Backend Rust | Memproses aksi admin `pay` (pindah ke `orders`, status `paid`) atau `delete` (hapus dari `waiting_payments`, status `deleted`). |
| `record_payment_and_settle_waiting(p_record)` | Backend Rust & `whatsapp-bot` | Menyimpan catatan ke `history_payments` (dedup via `whatsapp_message_id`) dan jika ada `waiting_payments` yang identitasnya cocok & dibuat sebelum waktu laporan, langsung memindahkannya ke `orders` dalam 1 transaksi. |
| `edit_order_items(p_order_number, p_expected_revision, p_items, p_actor)` | Backend Rust | Mengunci periode kasbon & katalog menu, memvalidasi `revision` + harga pembanding (`expectedPrice`), mencatat `order_item_changes`, lalu memperbarui `items` & `total_price`. |

### 5.4 Format Objek JSON & Kunci Identitas Penting

#### 1. Struktur `items` (JSONB pada `orders` & `waiting_payments`)
```json
[
  {
    "id": "m-1",
    "name": "Nasi 1 Porsi",
    "price": 5000,
    "qty": 2,
    "subtotal": 10000
  },
  {
    "id": "m-21",
    "name": "Ayam balado",
    "price": 8000,
    "qty": 1,
    "subtotal": 8000
  }
]
```

#### 2. Perhitungan `employee_key` (Konsisten di Rust, SQL, & JS)
```text
employee_key = SHA-256( JSON.stringify([ lower(trim(user_name)), lower(trim(normalize_company(company))), lower(trim(division)) ]) )
```
Menghasilkan string heksadesimal 64 karakter lowercase yang sama persis antara backend Rust (`src/kasbon.rs`), migrasi SQL (`008_company_bmt.sql`), dan frontend.

#### 3. Struktur Penyimpanan Lokal (`backend/data/store.json`)
Digunakan saat pengembangan lokal tanpa kredensial Supabase:
```json
{
  "menus": [ /* MenuItem[] */ ],
  "schedules": { "m-1": { "Senin": true, "Selasa": true, "...": true } },
  "orders": [ /* Order[] */ ],
  "waiting_payments": [ /* WaitingPayment[] */ ],
  "order_payment_status": [ /* OrderPaymentStatus[] */ ],
  "kasbon_payments": [ /* KasbonPayment[] */ ],
  "history_payments": [ /* HistoryPayment[] */ ],
  "order_item_changes": [ /* OrderItemChange[] */ ]
}
```
