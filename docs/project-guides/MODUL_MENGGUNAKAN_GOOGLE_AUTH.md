# Modul Implementasi & Pengaturan Autentikasi Google OAuth dan Email/Username Ogi Resto

Dari pembuatan kredensial OAuth di Google Cloud Console, aktivasi Supabase Auth, sampai verifikasi JWT di backend Rust dan integrasi profil pelanggan pada frontend Next.js statis.

**Tanggal:** 10 Desember 2026.<br>
**Proyek:** Ogi Resto, folder lokal `6/`.<br>
**Sumber:** perjalanan implementasi, perbaikan kendala praktik langsung di lokal, serta pemeriksaan kode aktual pada frontend Next.js, backend Rust, dan migrasi SQL Supabase.

> Modul ini merekam arsitektur, pengaturan, dan pelajaran praktik nyata selama membangun sistem autentikasi pelanggan Ogi Resto v6. Seluruh nomor baris kode mengacu pada kondisi aktual berkas di folder `6/`. Dokumen tidak menyimpan Client Secret, `SUPABASE_KEY` (`service_role`), password akun, alamat email pribadi, atau isi berkas `.env` nyata. Bagian yang belum dijalankan pada lingkungan produksi diberi penanda dengan jujur.

## Daftar isi

1. Tujuan dan batas desain autentikasi
2. Istilah penting sebelum memulai
3. Gambaran arsitektur dan alur sesi
4. Menyiapkan Google Cloud Console (OAuth 2.0)
5. Menyiapkan Supabase Dashboard (Providers, URL, dan Email)
6. Menjalankan migrasi database identitas pelanggan
7. Mengatur environment variable frontend dan backend
8. Bedah kode frontend: berkas dan nomor baris yang berpengaruh
9. Bedah kode backend Rust dan database: berkas dan nomor baris yang berpengaruh
10. Hubungan autentikasi dengan profil pelanggan dan checkout
11. Hubungan akun Google dengan login biasa (Email/Username + Password)
12. Kendala nyata saat praktik dan cara penyelesaiannya
13. Pengujian otomatis dan skenario verifikasi manual
14. Perpindahan dari lokal (`localhost`) ke domain produksi
15. Ringkasan status akhir, panduan perawatan, dan bacaan lanjutan

---

## 1. Tujuan dan batas desain autentikasi

Pada versi sebelumnya (`5/`), pelanggan harus mengetik ulang nama, perusahaan, dan divisi setiap kali memesan. Pada versi `6/`, aplikasi menambahkan akun pelanggan dengan dua metode masuk:

1. **Google OAuth 2.0** (*Lanjutkan dengan Google*).
2. **Email atau Nama Pengguna (Username) dan Password**, disertai verifikasi email dan fitur lupa/reset password.

Beberapa aturan bisnis dan keamanan menjadi batas kerja yang tidak boleh dilanggar:

| Ketentuan | Penerapan pada Ogi Resto `6/` |
| --- | --- |
| Tidak menyimpan password sendiri | Seluruh password, verifikasi email, refresh token, dan tautan reset dikelola oleh **Supabase Auth**. |
| Kompatibel dengan static export | Frontend tetap dibangun dengan `output: 'export'` dan `trailingSlash: true`; tidak menambah server-side API route di Next.js. |
| Otorisasi di backend | Endpoint profil, riwayat, dan checkout memverifikasi JWT ke Supabase Auth di sisi backend Rust, bukan hanya di tampilan. |
| Isolasi pelanggan dan admin | Akun pelanggan tidak pernah memperoleh hak admin; portal `/ogi` tetap memakai mekanisme autentikasi admin terpisah. |
| Identitas permanen (`customer_id`) | Nama lengkap tidak dipakai sebagai *primary key*; perubahan nama atau divisi tidak menulis ulang transaksi lama. |

---

## 2. Istilah penting sebelum memulai

Banyak kebingungan saat menyiapkan OAuth muncul karena istilah yang terdengar mirip tetapi berbeda fungsi.

| Istilah | Makna dan fungsi |
| --- | --- |
| **Project Ref (`<PROJECT_REF>`)** | Kode unik project Supabase pada URL `https://<PROJECT_REF>.supabase.co`. URL frontend dan backend harus menunjuk ke project yang sama. |
| **Client ID** | Pengenal publik aplikasi web Anda pada Google Cloud Console. Ditempel di Supabase Dashboard pada kolom **Client IDs**. |
| **Client Secret** | Kunci rahasia pasangan Client ID dari Google Cloud. Hanya disimpan di **Supabase Dashboard**, tidak pernah ditaruh di kode frontend. |
| **Authorized JavaScript origins** | Alamat asal browser tempat tombol login dibuka (misalnya `http://localhost:3000` atau `https://domain-anda.com`). Tidak boleh berisi path atau garis miring `/` di akhir. |
| **Authorized redirect URIs** | Alamat tujuan Google setelah pengguna menyetujui login. Untuk integrasi Supabase, alamat ini selalu `https://<PROJECT_REF>.supabase.co/auth/v1/callback`. |
| **Redirect URLs (Supabase)** | Daftar halaman aplikasi frontend yang diizinkan menerima kiriman balik dari Supabase setelah OAuth/verifikasi/reset selesai (`/auth/callback/` dan `/auth/reset/`). |
| **PKCE (`S256`)** | *Proof Key for Code Exchange*. Browser membuat kode rahasia sementara (`code_verifier`) dan hash SHA-256 (`code_challenge`) agar kode OAuth di URL tidak bisa dibajak pihak lain. |
| **`NEXT_PUBLIC_SUPABASE_ANON_KEY`** | Kunci publik (*publishable/anon key*) Supabase yang memang dirancang untuk dipakai browser. |
| **`SUPABASE_KEY` (`service_role`)** | Kunci server berhak penuh yang melewati RLS. Hanya boleh berada di `6/backend/.env` dan `6/ml/.env`, dilarang keras masuk frontend. |

---

## 3. Gambaran arsitektur dan alur sesi

### 3.1 Alur masuk pelanggan pada aplikasi

```text
Buka halaman utama (/)
        |
   [WelcomeIntro]
        |
Periksa sesi login (useCustomerAuthPresenter)
        |
        +---> Belum login ------------------> Halaman Masuk / Daftar (CustomerAuthView)
        |                                            |
        |                             +--------------+--------------+
        |                             |                             |
        |                      Google OAuth                 Email / Username
        |                    (PKCE S256 -> /auth/callback/)  (POST /api/customer/auth/*)
        |                             |                             |
        |                             +--------------+--------------+
        |                                            |
        +---> Sudah login, profil belum lengkap ----> Halaman Lengkapi Profil (mode="gate")
        |                                            | (Simpan ke PUT /api/customer/profile)
        |                                            v
        +---> Sudah login & profil lengkap ---------> Menu Utama Ogi Resto
```

### 3.2 Komunikasi antar layanan

```text
Browser Pelanggan (Next.js Static Export)
   |
   +--- OAuth Google / Reset / Refresh ---> Supabase Auth (/auth/v1/*) <---> Google OAuth 2.0
   |
   +--- Register / Login Username --------> Backend Rust (/api/customer/auth/*)
   |                                              |
   |                                              +---> Lookup username -> email (PostgreSQL)
   |                                              +---> Signup / Password Grant (Supabase Auth)
   |
   +--- Profil & Checkout (Bearer JWT) ---> Backend Rust (/api/customer/*, /api/orders)
                                                  |
                                                  +---> Verifikasi JWT (GET /auth/v1/user)
                                                  +---> Baca / Tulis Tabel customers & orders
```

---

## 4. Menyiapkan Google Cloud Console (OAuth 2.0)

Google Sign-In tidak memerlukan kartu kredit atau aktivasi *Free Trial / Billing*. Abaikan banner promosi *Start free* di bagian atas dashboard Google Cloud.

### 4.1 Ambil Callback URL dari Supabase terlebih dahulu

Sebelum membuka Google Cloud, salin dulu alamat callback resmi dari project Supabase Anda:

1. Buka **Supabase Dashboard** dan masuk ke project Ogi Resto.
2. Di menu kiri, pilih **Authentication > Sign In / Providers**.
3. Klik baris **Google**.
4. Di bagian paling bawah panel, salin nilai **Callback URL (for OAuth)** yang berbentuk:

```text
https://<PROJECT_REF>.supabase.co/auth/v1/callback
```

Biarkan tab Supabase terbuka karena nanti kita akan menempelkan Client ID dan Client Secret pada layar yang sama.

### 4.2 Mengatur Google Auth Platform (OAuth Consent Screen)

1. Buka https://console.cloud.google.com/ dan masuk dengan akun Google pengelola.
2. Pilih project yang sudah ada atau buat project baru (misalnya `Ogi Resto`) melalui pemilih project di pojok kiri atas.
3. Dari layar beranda Google Cloud, klik **APIs & Services**, lalu pada sidebar kiri klik **OAuth consent screen** (Google akan mengarahkan ke antarmuka **Google Auth Platform**).
4. Jika belum pernah dikonfigurasi, klik **Get Started** lalu isi bertahap:
   - **App name:** `Ogi Resto`
   - **User support email:** pilih email pengelola
   - **Audience:** pilih **External**
   - **Contact Information:** ketik email pengelola
   - Centang persetujuan kebijakan Google, lalu klik **Continue** dan **Create**.

### 4.3 Membuat OAuth Client (Web application)

1. Pada menu kiri **Google Auth Platform**, buka **Clients** (atau klik tombol **Create OAuth client** pada halaman **Overview**).
2. Isi formulir sebagai berikut:

| Kolom | Nilai untuk uji coba lokal | Catatan |
| --- | --- | --- |
| Application type | `Web application` | Wajib tipe web untuk browser Next.js. |
| Name | `Ogi Resto Web` | Nama penanda internal di Google Cloud. |
| Authorized JavaScript origins | `http://localhost:3000` | **Hanya domain + port**, tanpa path dan tanpa `/` di belakang. |
| Authorized redirect URIs | `https://<PROJECT_REF>.supabase.co/auth/v1/callback` | Tempel persis dari langkah 4.1. |

3. Klik **Create**.
4. Popup akan menampilkan **Client ID** dan **Client Secret**. Salin keduanya dan simpan dengan aman (jangan di-commit ke Git).

### 4.4 Mengatur akses pengguna (Testing vs Publish App)

Pada menu kiri **Google Auth Platform**, buka **Audience**:

- **Saat masih tahap uji coba (*Testing*):** klik **+ Add users** pada bagian **Test users**, lalu masukkan email Gmail yang dipakai mengetes. Akun Gmail di luar daftar ini akan diblokir Google selama status masih *Testing*.
- **Saat siap dipakai semua karyawan/pelanggan:** klik tombol **Publish App** lalu konfirmasi. Setelah berstatus *In production*, semua akun Gmail bisa langsung login.

---

## 5. Menyiapkan Supabase Dashboard (Providers, URL, dan Email)

### 5.1 Mengaktifkan Provider Google dan Email

1. Kembali ke tab **Supabase Dashboard > Authentication > Sign In / Providers**.
2. Buka **Google**:
   - Nyalakan toggle **Enable Sign in with Google** hingga berwarna hijau (**ON**).
   - Tempel **Client ID** ke kolom **Client IDs**.
   - Tempel **Client Secret** ke kolom **Client Secret (for OAuth)**.
   - Biarkan **Skip nonce checks** dalam posisi **OFF**.
   - Biarkan **Allow users without an email** dalam posisi **OFF** (email terverifikasi dibutuhkan sistem).
   - Scroll ke bawah dan klik **Save** sampai muncul notifikasi berhasil tersimpan.
   - Pastikan pada daftar provider kini tertulis status **Google — Enabled**.
3. Buka **Email**:
   - Pastikan **Enable Email provider** dalam posisi **ON**.
   - Pastikan **Confirm email** dalam posisi **ON** agar akun email/password wajib verifikasi sebelum dipakai memesan.
   - Klik **Save**.

### 5.2 Mengatur Site URL dan Redirect URLs

Buka **Authentication > URL Configuration**:

| Kolom | Nilai lokal | Nilai saat produksi |
| --- | --- | --- |
| Site URL | `http://localhost:3000` | `https://domain-anda.com` |
| Redirect URLs (baris 1) | `http://localhost:3000/auth/callback/` | `https://domain-anda.com/auth/callback/` |
| Redirect URLs (baris 2) | `http://localhost:3000/auth/reset/` | `https://domain-anda.com/auth/reset/` |

Klik **Save**.

> **Mengapa harus ada garis miring `/` di akhir?** Karena `6/frontend/next.config.mjs` baris 10 mengaktifkan `trailingSlash: true`. Tanpa trailing slash yang cocok di daftar *Redirect URLs*, Supabase akan menolak tujuan redirect dan mengembalikan pengguna ke *Site URL* (`/`).

### 5.3 Perbedaan pengiriman email development vs produksi

| Mode | Layanan SMTP | Batasan & catatan |
| --- | --- | --- |
| Development (lokal) | SMTP bawaan Supabase (`noreply@mail.app.supabase.io`) | Langsung berjalan tanpa setup tambahan, namun memiliki batas pengiriman ketat per jam (*rate limit*). |
| Produksi | **Custom SMTP** (**Project Settings > Authentication > SMTP Settings**) | Disarankan memakai layanan seperti Resend, Brevo, Postmark, atau Amazon SES dengan domain terverifikasi (SPF/DKIM/DMARC) agar email verifikasi dan reset password stabil untuk seluruh karyawan. |

---

## 6. Menjalankan migrasi database identitas pelanggan

Autentikasi Supabase menyimpan akun di skema internal `auth.users`. Profil bisnis Ogi Resto disimpan di tabel `public.customers` yang terhubung lewat kolom `auth_user_id`.

Jalankan migrasi berikut pada **Supabase SQL Editor** secara berurutan (lakukan backup database terlebih dahulu sebelum migrasi produksi):

1. `6/backend/migrations/009_customers_auth_profiles.sql` — membuat tabel `public.customers`, tabel divisi terkelola `public.divisions`, dan tabel log `public.customer_profile_audit_logs`.
2. `6/backend/migrations/010_customer_identity_links.sql` — menambah kolom `customer_id` yang kompatibel mundur (*nullable*) pada tabel transaksi agar data lama tetap terbaca.
3. `6/backend/migrations/012_customer_username.sql` — menambahkan kolom `username VARCHAR(60)` dan indeks unik *case-insensitive* `uq_customers_username_lower` (`LOWER(BTRIM(username))`) agar pelanggan bisa login menggunakan nama pengguna.

Pemeriksaan singkat setelah migrasi di Supabase SQL Editor:

```sql
SELECT column_name, data_type
FROM information_schema.columns
WHERE table_schema = 'public'
  AND table_name = 'customers'
ORDER BY ordinal_position;
```

Pastikan kolom `id`, `auth_user_id`, `email`, `full_name`, `username`, `company`, `division`, `default_location`, dan `profile_completed` sudah tersedia.

---

## 7. Mengatur environment variable frontend dan backend

### 7.1 Frontend (`6/frontend/.env.local`)

Salin dari `6/frontend/.env.example` lalu isi nilai sesuai project Supabase Anda:

```env
NEXT_PUBLIC_API_URL=http://localhost:5000/api
NEXT_PUBLIC_CUSTOMER_AUTH_ENABLED=true
NEXT_PUBLIC_SUPABASE_URL=https://<PROJECT_REF>.supabase.co
NEXT_PUBLIC_SUPABASE_ANON_KEY=<SUPABASE_PUBLISHABLE_OR_ANON_KEY>
```

Catatan penting:
- `NEXT_PUBLIC_SUPABASE_URL` harus memiliki `<PROJECT_REF>` yang **sama persis** dengan project Supabase tempat Anda menyalakan provider Google pada Bab 5.
- Setiap kali mengubah `.env.local` di mode development, hentikan lalu jalankan ulang `npm.cmd run dev` di folder `6/frontend`.
- Pada build statis produksi (`npm.cmd run build`), variabel `NEXT_PUBLIC_*` tertanam ke dalam bundel JS saat waktu build.

### 7.2 Backend (`6/backend/.env`)

Salin dari `6/backend/.env.example` dan pastikan tiga variabel autentikasi pelanggan ini terisi:

```env
SUPABASE_URL=https://<PROJECT_REF>.supabase.co
SUPABASE_KEY=<SUPABASE_SERVICE_ROLE_KEY>
REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true
```

Catatan penting:
- `SUPABASE_KEY` pada backend adalah kunci `service_role` (rahasia server). Jangan pernah menaruhnya di `6/frontend/.env.local`.
- Setiap kali mengubah `6/backend/.env` atau kode Rust, restart `cargo run` (lokal) atau `systemctl restart ogi-backend` (VPS).

---

## 8. Bedah kode frontend: berkas dan nomor baris yang berpengaruh

Bagian ini memetakan **setiap berkas frontend di `6/frontend`** yang terlibat dalam autentikasi beserta nomor baris aktualnya agar mudah dilacak saat pemeliharaan atau pengembangan lanjutan.

### 8.1 Konfigurasi Next.js Static Export

| Berkas | Baris | Simbol / bagian | Peran |
| --- | --- | --- | --- |
| `6/frontend/next.config.mjs` | **9–10** | `output: 'export'`, `trailingSlash: true` | Menentukan mode static export produksi dan akhiran `/` pada route `/auth/callback/` dan `/auth/reset/`. |
| `6/frontend/next.config.mjs` | **14–18** | `rewrites()` | Meneruskan `/api/*` ke `http://localhost:5000/api/*` saat menjalankan `npm.cmd run dev`. |

### 8.2 Model Autentikasi (`6/frontend/app/models/customerAuthModel.js`)

| Baris | Fungsi / simbol | Penjelasan cara kerja |
| --- | --- | --- |
| **5–10** | `SUPABASE_URL`, `SUPABASE_ANON_KEY`, `inFlightPkceByCode` | Membaca env publik dan menyimpan `Map` deduplikasi request PKCE agar render ganda React Strict Mode tidak menukar `code` dua kali. |
| **12–51** | `savePkceVerifier`, `readPkceVerifier`, `clearPkceVerifier` | Menyimpan `code_verifier` di `sessionStorage` sekaligus cadangan `localStorage` berdurasi 15 menit (`PKCE_TTL_MS`), lalu membersihkannya setelah tukar token selesai. |
| **53–66** | `isSupabaseAuthConfigured`, `isCustomerAuthEnabled` | Mengecek apakah env Supabase sudah diisi (bukan placeholder) dan apakah gerbang autentikasi pelanggan aktif. |
| **77–98** | `friendlyAuthError` | Menerjemahkan pesan error mentah Supabase (`provider is not enabled`, `email not confirmed`, `invalid login credentials`, `already registered`, `rate limit`) ke bahasa Indonesia yang mudah dipahami. |
| **100–141** | `getStoredCustomerSession`, `saveCustomerSession`, `clearCustomerSession` | Membaca, menyimpan sesi (`access_token`, `refresh_token`, `expires_at`), dan membersihkan sesi saat logout atau kedaluwarsa. |
| **143–156** | `base64UrlEncode`, `createPkcePair` | Menghasilkan 32 byte acak `verifier` dan hash SHA-256 `challenge` menggunakan Web Crypto API browser. |
| **159–173** | `startGoogleLogin` | Menyimpan `verifier`, membentuk parameter PKCE `S256` dengan `redirect_to=${origin}/auth/callback/`, lalu mengalihkan browser ke `/auth/v1/authorize`. |
| **175–236** | `completeOAuthCallback` | Memproses balik OAuth: jika ada `?code=`, menukarnya lewat `POST /auth/v1/token?grant_type=pkce` (dengan deduplikasi `inFlightPkceByCode`); jika ada `#access_token=`, menyimpan sesi implicit hash. |
| **238–260** | `registerWithEmail` | Mengirim `full_name`, `username`, `email`, `password`, dan `emailRedirectTo` ke backend Rust `POST /api/customer/auth/register`. |
| **262–282** | `loginWithIdentifier`, `loginWithEmail` | Mengirim `identifier` (Email atau Nama Pengguna) dan `password` ke backend Rust `POST /api/customer/auth/login`, lalu menyimpan sesi. |
| **284–302** | `resendVerificationEmail` | Memanggil `POST /auth/v1/resend?redirect_to=.../auth/callback/` (query string) untuk mengirim ulang tautan verifikasi email. |
| **304–322** | `requestPasswordReset` | Memanggil `POST /auth/v1/recover?redirect_to=.../auth/reset/` (query string) untuk mengirim tautan reset password. |
| **324–338** | `updatePasswordWithToken` | Memanggil `PUT /auth/v1/user` memakai Bearer token recovery untuk menyimpan password baru. |
| **340–370** | `refreshSession`, `logout` | Memperpanjang sesi dengan `grant_type=refresh_token` dan memanggil `POST /auth/v1/logout` saat pengguna keluar. |

### 8.3 Model Profil & Presenter Sesi

| Berkas | Baris | Fungsi / simbol | Peran |
| --- | --- | --- | --- |
| `6/frontend/app/models/customerModel.js` | **3–8** | `getMe`, `updateProfile`, `getMyOrders`, `getDivisions` | Klien HTTP yang menyertakan `Authorization: Bearer <token>` ke endpoint profil backend Rust. |
| `6/frontend/app/presenters/useCustomerAuthPresenter.js` | **12–21** | `useCustomerAuthPresenter` | Mengelola state `status` (`checking`, `unauthenticated`, `incomplete_profile`, `ready`, `disabled`), `customer`, `authMeta`, `sessionNotice`, dan `profileToast`. |
| `6/frontend/app/presenters/useCustomerAuthPresenter.js` | **23–44** | `loadSessionAndProfile` (penangkap hash root) | Jika tautan email (`#access_token=...&type=recovery` atau `signup`) jatuh ke `/`, otomatis meneruskannya ke `/auth/reset/` atau `/auth/callback/`. |
| `6/frontend/app/presenters/useCustomerAuthPresenter.js` | **58–107** | Refresh otomatis & `customerModel.getMe` | Memperbarui token yang hampir kedaluwarsa, memverifikasi sesi ke backend, dan mengarahkan pengguna ke menu utama atau form lengkapi profil. |
| `6/frontend/app/presenters/useCustomerAuthPresenter.js` | **115–143** | `handleSaveProfile`, `clearProfileToast` | Menyimpan profil ke `PUT /api/customer/profile` dan memicu toast konfirmasi otomatis 4,5 detik. |
| `6/frontend/app/presenters/useCustomerAuthPresenter.js` | **145–153** | `handleLogout` | Memanggil `customerAuthModel.logout()`, mengosongkan state sesi, dan menampilkan notifikasi keluar akun. |

### 8.4 Halaman dan Komponen Tampilan

| Berkas | Baris | Komponen / bagian | Peran |
| --- | --- | --- | --- |
| `6/frontend/app/views/CateringView.js` | **84–105** | Gerbang masuk sebelum menu utama | Menahan tampilan katalog saat `status === 'checking'`, menampilkan `CustomerAuthView` saat belum login, dan `CustomerProfileModalView` (`mode="gate"`) jika profil belum lengkap. |
| `6/frontend/app/views/CateringView.js` | **271–308** | Modal `Ubah Profil` & `.ogi-toast-host` | Menampilkan modal ubah profil dan portal toast konfirmasi bertema Ogi Resto setelah profil disimpan. |
| `6/frontend/app/views/CustomerAuthView.js` | **162–231** | `CustomerAuthView` & timer | State form Masuk/Daftar/Lupa Password, animasi karcis tangan pelayan, serta auto-dismiss 5 detik untuk banner sukses & keluar akun. |
| `6/frontend/app/views/CustomerAuthView.js` | **233–347** | `handleGoogle`, `handleSubmit`, `handleResend` | Validasi input, pemicu Google OAuth, pendaftaran nama+username+email, login email/username, dan reset password. |
| `6/frontend/app/views/CustomerProfileModalView.js` | **8–97** | `CustomerProfileModalView` & `handleSubmit` | Mengisi awal nama dari Google (`authMeta?.suggested_name`), default perusahaan `PT BMT`, memilih divisi terkelola, serta mengirim pembaruan profil. |
| `6/frontend/app/auth/callback/page.js` | **8–85** | `AuthCallbackPage` | Route `/auth/callback/` yang memanggil `completeOAuthCallback`, menampilkan pesan error jelas jika gagal/batal, atau mengarahkan ke `/` jika berhasil. |
| `6/frontend/app/auth/reset/page.js` | **35–130** | `AuthResetPasswordPage` | Route `/auth/reset/` yang membaca token `#access_token` / `?code=`, mendeteksi tautan kedaluwarsa, dan menyimpan password baru lewat `updatePasswordWithToken`. |

---

## 9. Bedah kode backend Rust dan database: berkas dan nomor baris yang berpengaruh

Backend Rust (`6/backend`) berperan sebagai penegak keamanan utama agar otorisasi, resolusi username, dan kepemilikan pesanan tidak bergantung pada browser.

### 9.1 Modul Verifikasi & Supabase Auth Client (`6/backend/src/customer_auth.rs`)

| Baris | Fungsi / simbol | Peran |
| --- | --- | --- |
| **42–73** | `CustomerAuthConfig::from_env` | Memuat `SUPABASE_URL`, `SUPABASE_KEY`, dan `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT`. |
| **84–89** | `is_supabase_configured` | Mengecek kesiapan URL dan key Supabase sebelum menjalankan request Auth. |
| **170–288** | `verify_token` | Memverifikasi Bearer JWT ke `GET ${SUPABASE_URL}/auth/v1/user`, memastikan `email_confirmed_at`/`confirmed_at` terisi (menolak `403` jika belum verifikasi email), lalu mengembalikan `VerifiedCustomerAuth` (`auth_user_id`, `email`, `provider`, `suggested_name`, `suggested_username`). |
| **290–352** | `signup_email_password` | Memanggil `POST ${SUPABASE_URL}/auth/v1/signup` dengan `?redirect_to=` pada query string dan metadata `full_name` + `username`, serta menolak email yang sudah terdaftar (`409`). |
| **354–405** | `login_email_password` | Memanggil `POST ${SUPABASE_URL}/auth/v1/token?grant_type=password` ke Supabase Auth dan mengembalikan error ramah jika kredensial salah atau email belum terverifikasi. |

### 9.2 Validasi Identitas & Profil (`6/backend/src/customers.rs`)

| Baris | Fungsi / simbol | Peran |
| --- | --- | --- |
| **33–58** | `validate_username` | Memvalidasi format username (3–40 karakter, hanya huruf, angka, `.`, `_`, `-`, dan tidak boleh mengandung `@`). |
| **60–143** | `validate_profile_input` | Memastikan `full_name` wajib, `company` otomatis menjadi `PT BMT` jika kosong, `division` wajib, dan `username` opsional tervalidasi. |
| **145–164** | `infer_profile_change_type` | Menentukan jenis perubahan secara otomatis di sisi server (`initial`, `transfer` jika perusahaan/divisi berubah, atau `correction` untuk koreksi nama/lokasi) tanpa membebani form pengguna. |

### 9.3 Route & Handler HTTP (`6/backend/src/server.rs`)

| Baris | Endpoint / handler | Peran |
| --- | --- | --- |
| **176–184** | `build_router` | Mendaftarkan seluruh endpoint pelanggan: `/api/customer/auth/register`, `/api/customer/auth/login`, `/api/customer/me`, `/api/customer/profile`, `/api/customer/orders`, dan `/api/orders`. |
| **338–425** | `submit_order_handler` | Memverifikasi token pelanggan saat checkout, menolak `customer_id` palsu yang tidak cocok dengan sesi (`403`), dan mengisi identitas pesanan dari profil terverifikasi. |
| **1214–1235** | `customer_me_handler` | `GET /api/customer/me`: memverifikasi token, mengambil/membuat profil pelanggan, lalu mengembalikan status `profile_completed` dan daftar `divisions`. |
| **1237–1251** | `customer_update_profile_handler` | `PUT /api/customer/profile`: memvalidasi profil + username unik, menyimpan perubahan, dan mencatat audit log. |
| **1253–1266** | `customer_orders_handler` | `GET /api/customer/orders`: hanya mengambil pesanan milik `customer_id` yang sesuai token aktif. |
| **1430–1522** | `customer_register_handler` | `POST /api/customer/auth/register`: memeriksa keunikan username terlebih dahulu, memanggil `signup_email_password`, lalu menyimpan nama lengkap & username awal ke `public.customers`. |
| **1524–1585** | `customer_login_handler` | `POST /api/customer/auth/login`: jika `identifier` mengandung `@` langsung dipakai sebagai email; jika tidak, mencari email lewat `find_customer_by_username` di server. Username yang tidak ditemukan langsung mengembalikan `401` generik tanpa membocorkan informasi akun. |

### 9.4 Operasi Database (`6/backend/src/db.rs` dan migrasi)

| Berkas | Baris | Fungsi / objek | Peran |
| --- | --- | --- | --- |
| `6/backend/src/db.rs` | **2933–3015** | `get_or_create_customer` | Mencari baris `customers` berdasarkan `auth_user_id`, atau membuat baris baru ketika akun Google/Email pertama kali masuk. |
| `6/backend/src/db.rs` | **3016–3162** | `update_customer_profile` | Menyimpan profil, memeriksa bentrok username, dan menulis jejak ke `customer_profile_audit_logs` tanpa menyentuh tabel `orders` lama. |
| `6/backend/src/db.rs` | **3163–3185** | `get_customer_orders` | Mengambil riwayat pesanan khusus milik satu `customer_id`. |
| `6/backend/src/db.rs` | **3832–3880** | `find_customer_by_username` | Mencari akun berdasarkan username secara *case-insensitive*. |
| `6/backend/src/db.rs` | **3882–3940** | `upsert_initial_customer_on_signup` | Menyimpan `full_name` dan `username` awal segera setelah pendaftaran email berhasil di Supabase Auth. |
| `6/backend/migrations/009_customers_auth_profiles.sql` | **1–110** | Skema profil & divisi | Definisi tabel `customers`, `divisions`, dan `customer_profile_audit_logs`. |
| `6/backend/migrations/012_customer_username.sql` | **1–10** | Kolom `username` | Menambahkan kolom `username` serta indeks unik `uq_customers_username_lower`. |

---

## 10. Hubungan autentikasi dengan profil pelanggan dan checkout

1. **Login pertama (Google maupun Email):** setelah sesi terverifikasi, `GET /api/customer/me` mengembalikan `profile_completed: false` karena divisi belum diisi. Pengguna diarahkan sekali ke halaman **Lengkapi Profil**:
   - Pengguna Google mendapat isian awal **Nama Lengkap** dari profil Google untuk dikonfirmasi.
   - **Perusahaan** otomatis diisi default `PT BMT` dan boleh diubah bila diperlukan.
   - **Divisi** dipilih dari daftar terkelola pada tabel `public.divisions`.
2. **Checkout otomatis:** saat memesan, form checkout tidak meminta pengetikan ulang nama/perusahaan/divisi. Identitas ditampilkan sebagai ringkasan terverifikasi disertai tautan **Ubah profil**.
3. **Pembaruan profil:** pengguna dapat mengubah data diri kapan saja lewat menu akun di pojok kanan atas header (**Ubah Profil Saya**). Setelah disimpan, aplikasi menampilkan toast konfirmasi bertema Ogi Resto selama 4,5 detik, dan perubahan hanya berlaku untuk pesanan baru (pesanan lama tetap menyimpan *snapshot* historisnya).

---

## 11. Hubungan akun Google dengan login biasa (Email/Username + Password)

Pertanyaan yang sering muncul saat praktik: *"Jika saya sudah login dengan Google memakai `youremail@gmail.com`, apakah bisa langsung login biasa dengan email itu?"*

1. **Akun Google tidak memiliki password lokal secara default.** Password akun Gmail Anda tidak pernah dikirim atau disimpan ke Ogi Resto maupun Supabase. Oleh karena itu, mencoba login biasa langsung dengan email tersebut akan ditolak (*Email/nama pengguna atau password salah*).
2. **Daftar ulang dengan email yang sama juga ditolak.** Sistem mencegah pendaftaran ulang email yang sudah dipakai Google agar tidak ada pengambilalihan akun tanpa verifikasi kepemilikan email.
3. **Cara resmi menambahkan password lokal pada akun Google:**
   - Klik **Lupa password?** pada halaman masuk.
   - Masukkan email Gmail akun Google Anda.
   - Buka email dari Supabase dan klik **Reset password** → buat password baru di `/auth/reset/`.
   - Setelah tersimpan, **satu `customer_id` dan profil yang sama** kini dapat masuk melalui **Google** maupun melalui **Email / Nama Pengguna + Password baru**.
4. **Sebaliknya (Daftar Email dulu, lalu login Google):** jika email sudah terverifikasi, Supabase Auth menautkan identitas Google secara otomatis (*official identity linking*) ke akun yang sama tanpa menghapus profil maupun pesanan lama.

---

## 12. Kendala nyata saat praktik dan cara penyelesaiannya

Seluruh kendala berikut benar-benar muncul saat pengujian langsung di lokal dan sudah diperbaiki pada kode `6/`:

### 12.1 `{"code":400,"error_code":"validation_failed","msg":"Unsupported provider: provider is not enabled"}`
- **Penyebab:** Toggle **Enable Sign in with Google** di Supabase Dashboard memang dinyalakan, tetapi kolom **Client IDs** dan **Client Secret (for OAuth)** masih kosong sehingga belum tersimpan sebagai *Enabled* (atau `NEXT_PUBLIC_SUPABASE_URL` menunjuk ke `<PROJECT_REF>` yang berbeda).
- **Solusi:** Isi kedua kredensial dari Google Cloud Console, klik **Save** sampai berstatus **Enabled**, lalu pastikan `<PROJECT_REF>` di address bar browser sama dengan project di Supabase Dashboard.

### 12.2 `Invalid Origin: URIs must not contain a path or end with "/"` di Google Cloud
- **Penyebab:** Alamat callback Supabase (`https://<PROJECT_REF>.supabase.co/auth/v1/callback`) keliru dimasukkan ke kolom **Authorized JavaScript origins**.
- **Solusi:** Pindahkan URL `/auth/v1/callback` ke bagian **Authorized redirect URIs**. Bagian **Authorized JavaScript origins** hanya berisi `http://localhost:3000` (dan nanti `https://domain-anda.com`).

### 12.3 `Sesi callback Google tidak lengkap atau sudah kedaluwarsa` saat `next dev`
- **Penyebab:** React 19 Strict Mode di mode development menjalankan `useEffect` pada `/auth/callback/` dua kali berturut-turut. Panggilan pertama langsung menghapus `code_verifier` dari `sessionStorage` sebelum panggilan kedua sempat membacanya.
- **Solusi:** Menambahkan peta deduplikasi `inFlightPkceByCode` dan penyimpanan cadangan `localStorage` bertimer 15 menit pada `6/frontend/app/models/customerAuthModel.js` baris **12–51** dan **192–223**. Kedua pemanggilan Strict Mode kini berbagi satu *promise* tukar kode yang sama.

### 12.4 Klik tautan *Reset password* di Gmail kembali ke halaman login `/` tanpa form password baru
- **Penyebab:** Endpoint REST GoTrue Supabase (`POST /auth/v1/recover` dan `POST /auth/v1/signup`) membaca parameter `redirect_to` dari **query string URL** (`?redirect_to=...`), bukan dari body JSON. Karena sebelumnya dikirim di body JSON, Supabase mengabaikannya dan mengarahkan balik ke Site URL (`/`).
- **Solusi:**
  1. Memindahkan `redirect_to` ke query string pada `customerAuthModel.js` baris **289–316** dan `customer_auth.rs` baris **322–324**.
  2. Menambahkan pengaman di `useCustomerAuthPresenter.js` baris **28–44** agar jika tautan `#access_token=...&type=recovery` tetap jatuh ke `/`, browser otomatis diarahkan ke `/auth/reset/`.

---

## 13. Pengujian otomatis dan skenario verifikasi manual

Bedakan antara hal yang sudah diuji otomatis pada kode dan hal yang perlu diverifikasi langsung terhadap layanan eksternal nyata:

### 13.1 Pengujian otomatis yang sudah lulus di `6/`
- **Backend Rust (`cargo test`):** 12/12 lulus (mencakup otorisasi pelanggan vs admin, validasi username unik, penolakan identifier tidak dikenal secara *fail-closed*, checkout memakai profil terverifikasi, penolakan spoofing `customer_id`, dan kompatibilitas data lama).
- **Frontend Next.js:** ESLint 0 error, `npm.cmd run build` (static export 7/7 halaman termasuk `/auth/callback` dan `/auth/reset`) lulus, serta 11/11 unit test presenter lulus.

### 13.2 Verifikasi manual yang sudah & perlu dijalankan langsung
| Skenario uji | Status saat pencatatan modul |
| --- | --- |
| Login Google OAuth dari `http://localhost:3000` sampai menu utama | Sudah diuji langsung dan berhasil |
| Logout & muncul notifikasi keluar akun (hilang otomatis 5 detik) | Sudah diuji langsung dan berhasil |
| Lupa password → klik tautan email → simpan password baru di `/auth/reset/` | Sudah diuji langsung dan berhasil |
| Daftar akun baru memakai email + username → verifikasi email → login pakai username | Perlu diverifikasi langsung dengan email baru / alias (`nama+test@gmail.com`) |
| Login Google dengan akun karyawan lain setelah **Publish App** | Belum diuji; dijalankan setelah status Google Cloud diubah ke *In production* |
| Pengiriman email massal lewat **Custom SMTP** produksi | Belum diuji; dijalankan setelah Custom SMTP dipasang di Supabase produksi |

---

## 14. Perpindahan dari lokal (`localhost`) ke domain produksi

Ketika frontend statis sudah di-deploy ke domain publik (misalnya `https://ogiresto.com` di Cloudflare Pages) dan backend Rust berjalan di VPS:

1. **Google Cloud Console (Clients > Ogi Resto Web):**
   - Tambahkan `https://ogiresto.com` pada **Authorized JavaScript origins** (boleh berdampingan dengan `http://localhost:3000` selama masih sering mengembangkan di lokal).
   - **Authorized redirect URIs** (`https://<PROJECT_REF>.supabase.co/auth/v1/callback`) **tidak perlu diubah**.
2. **Google Cloud Console (Audience):**
   - Klik **Publish App** agar semua akun Gmail bisa login tanpa daftar *Test users*.
3. **Supabase Dashboard (Authentication > URL Configuration):**
   - Ubah **Site URL** menjadi `https://ogiresto.com`.
   - Tambahkan `https://ogiresto.com/auth/callback/` dan `https://ogiresto.com/auth/reset/` ke **Redirect URLs**, lalu klik **Save**.
4. **Supabase Dashboard (Custom SMTP):**
   - Aktifkan Custom SMTP agar verifikasi pendaftaran dan reset password tidak terbentur batas pengiriman gratis.
5. **Environment & Build ulang:**
   - Pastikan environment build frontend memuat `NEXT_PUBLIC_API_URL` (HTTPS VPS/domain API), `NEXT_PUBLIC_SUPABASE_URL`, `NEXT_PUBLIC_SUPABASE_ANON_KEY`, dan `NEXT_PUBLIC_CUSTOMER_AUTH_ENABLED=true`, lalu jalankan build & deploy frontend.
   - Pastikan `6/backend/.env` di VPS memuat `SUPABASE_URL`, `SUPABASE_KEY` (`service_role`), dan `REQUIRE_CUSTOMER_AUTH_FOR_CHECKOUT=true`, lalu restart layanan `ogi-backend`.

---

## 15. Ringkasan status akhir, panduan perawatan, dan bacaan lanjutan

### 15.1 Perubahan apa yang perlu tindakan apa?

| Perubahan yang dilakukan | Tindakan yang diperlukan |
| --- | --- |
| Mengubah Client ID / Client Secret di Supabase Dashboard | Klik **Save** di Supabase; tidak perlu rebuild frontend/backend. |
| Menambah domain baru di Google Cloud & Supabase Redirect URLs | Klik **Save** di kedua dashboard; berlaku langsung. |
| Mengubah `NEXT_PUBLIC_*` di frontend | Wajib restart `npm.cmd run dev` (lokal) atau rebuild + redeploy frontend statis (produksi). |
| Mengubah `SUPABASE_URL` / `SUPABASE_KEY` di `6/backend/.env` | Cukup restart proses backend Rust (`cargo run` / `systemctl restart ogi-backend`). |
| Mengubah kode Rust di `6/backend/src/customer_auth.rs` atau `server.rs` | Wajib `cargo test`, `cargo build --release`, dan restart layanan backend. |

### 15.2 Dokumentasi proyek terkait
- [Panduan Operasional Lengkap v6](./PANDUAN_OPERASIONAL_V6.md)
- [Dokumentasi Portofolio ML Ogi Resto](./PORTOFOLIO_ML_OGI_RESTO.md)
- [Modul Deployment VPS Ogi Resto](./MODUL_DEPLOYMENT_VPS_OGI_RESTO.md)

### 15.3 Bacaan resmi lanjutan
- [Supabase Auth — Login with Google](https://supabase.com/docs/guides/auth/social-login/auth-google)
- [Supabase Auth — Redirect URLs & PKCE Flow](https://supabase.com/docs/guides/auth/redirect-urls)
- [Supabase Auth — Custom SMTP](https://supabase.com/docs/guides/auth/auth-smtp)
- [Google Identity — OAuth 2.0 for Web Applications](https://developers.google.com/identity/protocols/oauth2)

---

**Batas pencatatan:** Alur Google OAuth, logout, dan reset password telah diverifikasi langsung pada lingkungan lokal (`http://localhost:3000`) bersama backend Rust dan Supabase pada 10 Desember 2026. Langkah migrasi ke domain produksi, *Publish App* Google, dan *Custom SMTP* dicatat sebagai panduan siap pakai untuk tahap deployment berikutnya.
