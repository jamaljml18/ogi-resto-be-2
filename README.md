# Ogi Resto Backend (Rust / Axum)

Server REST API utama untuk aplikasi katering **Ogi Resto**, dibangun menggunakan **Rust (Axum 0.7 + Tokio + Reqwest)**. Backend ini menjadi satu-satunya gerbang data antara frontend Next.js dan database **Supabase PostgreSQL** (serta menyediakan mode fallback JSON lokal untuk development).

> Untuk penjelasan detail mengenai arsitektur FE & BE, diagram alur komunikasi, daftar seluruh endpoint API, dan struktur tabel/JSON secara lengkap, lihat **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## Gambaran Umum & Tanggung Jawab

- **Katalog & Jadwal Menu**: Menyajikan menu harian sesuai hari WIB (`Senin`–`Minggu`) serta CRUD master menu dan jadwal untuk admin.
- **Pemesanan & Validasi Harga Server-Side**: Menghitung ulang seluruh harga item dari master `menus`. Pesanan **Kasbon** langsung dicatat ke `orders`, sedangkan **Cash/Transfer** masuk ke `waiting_payments` hingga dikonfirmasi bayar.
- **Autentikasi Admin Stateless**: Token Bearer bertanda tangan **HMAC-SHA256** (masa berlaku 24 jam) tanpa session store tambahan.
- **Pengelolaan Pesanan & Edit Data**: Mendukung filter multi-dimensi, ringkasan harian per pemesan, edit item menu (*optimistic locking* via `revision` + jejak audit), edit nama pelanggan per pesanan maupun per periode Kasbon Bulanan, serta ekspor CSV berproteksi *CSV Injection*.
- **Rekap Kasbon & Riwayat Pembayaran**: Agregasi matriks kasbon harian per bulan, pencatatan pelunasan manual, manajemen catatan pembayaran (manual/WhatsApp), dan webhook Meta Cloud API opsional.
- **Dual Storage & Keamanan**:
  - **Supabase Cloud PostgreSQL** (PostgREST + RPC + RLS fail-closed, wajib memakai `service_role` / secret key).
  - **JSON Lokal** (`data/store.json`) untuk development cepat tanpa kredensial cloud (otomatis dinonaktifkan di Vercel).

## Struktur Folder

```text
backend/
├── docs/
│   └── ARCHITECTURE.md   # Dokumentasi arsitektur FE/BE, komunikasi, & struktur data lengkap
├── migrations/           # Skrip migrasi SQL 001–008 untuk Supabase PostgreSQL
├── src/                  # 15 modul Rust (server, db, auth, kasbon, order_editing, csv_util, dll.)
├── tests/                # Integration & unit tests (api_integration.rs)
├── schema.sql            # Skema lengkap database Supabase (tabel, trigger, RLS, RPC, seed)
├── Cargo.toml            # Manifest & dependensi Rust
└── .env.example          # Template konfigurasi environment
```

## Konfigurasi Environment

Salin `.env.example` menjadi `.env`, lalu sesuaikan:

| Variabel | Wajib | Keterangan |
| --- | --- | --- |
| `PORT` | Opsional | Port server HTTP (default `5000`). |
| `ADMIN_USERNAME` | Ya | Username login portal admin. |
| `ADMIN_PASSWORD` | Ya | Password login portal admin. |
| `JWT_SECRET` | Ya | Kunci rahasia penandatanganan token HMAC-SHA256. |
| `SUPABASE_URL` | Produksi | URL proyek Supabase (kosongkan untuk mode JSON lokal). |
| `SUPABASE_KEY` | Produksi | `service_role` / secret key Supabase (**bukan** `anon`/`publishable`). |
| `WHATSAPP_VERIFY_TOKEN`, `WHATSAPP_APP_SECRET`, `WHATSAPP_PHONE_NUMBER_ID` | Opsional | Diperlukan hanya jika mengaktifkan Meta WhatsApp Cloud API webhook. |

## Menjalankan & Pengujian

```powershell
# Development (default berjalan di http://localhost:5000)
cargo run

# Production build
cargo run --release

# Menjalankan seluruh unit & integration tests
cargo test
```

## Komponen Terkait

- **Frontend**: `../frontend` ([README Frontend](../frontend/README.md))
- **Bot Grup WhatsApp**: `../whatsapp-bot` ([README WhatsApp Bot](../whatsapp-bot/README.md))
- **Dokumentasi Arsitektur & Struktur Data**: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
