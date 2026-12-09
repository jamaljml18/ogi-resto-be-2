# Modul Perjalanan Deployment Ogi Resto ke VPS

Dari membeli VPS sampai backend Rust berjalan dengan HTTPS dan perpanjangan sertifikat otomatis.

**Tanggal:** 4 Desember 2026.<br>
**Proyek:** Ogi Resto, folder lokal `5/`.<br>
**Sumber:** perjalanan praktik dan keluaran terminal yang dibagikan selama pendampingan, dilengkapi pemeriksaan konfigurasi proyek lokal.

> Modul ini merekam setup yang sudah dilakukan. Perintah disusun kembali agar mudah dipelajari; tidak semua keluaran instalasi pernah ditampilkan lengkap. Bagian yang belum dikerjakan diberi penanda. Jangan menjalankan ulang seluruh instalasi pada server yang sudah selesai disiapkan. Dokumen tidak menyimpan password, isi .env, atau private key.

## Daftar isi

1. Tujuan dan pemilihan VPS
2. Hostname, IP, domain, dan password
3. Login SSH dan membaca terminal
4. Pemeriksaan awal server
5. Pengguna aplikasi dan instalasi Rust
6. Mengambil kode dan build backend
7. Mengunggah environment
8. Pengujian backend
9. Backend sebagai layanan systemd
10. Nginx dan validasi sertifikat
11. Certbot dan kendala jaringan
12. Penerbitan sertifikat IP
13. Mengaktifkan HTTPS
14. Renewal otomatis dan pengujian
15. Panduan perawatan
16. Ringkasan masalah, status akhir, dan referensi
17. Menutup SSH dan memperbarui backend melalui GitHub

## 1. Tujuan dan pemilihan VPS

Aplikasi sebelumnya dijalankan dari PC dengan tunneling. Tujuannya adalah membuat backend tersedia tanpa bergantung pada PC pribadi, termasuk ketika terminal lokal ditutup.

Backend sudah menggunakan Rust. Frontend tetap Next.js dengan static export. Bot WhatsApp tetap Node.js; tidak perlu berpindah bahasa agar bisa ditempatkan pada VPS yang sama.

| Komponen | Penempatan yang dipilih |
| --- | --- |
| Frontend statis | Cloudflare Pages, belum deploy pada akhir catatan |
| Backend Rust | VPS Rumahweb |
| Database | Supabase PostgreSQL |
| Bot WhatsApp | Direncanakan di VPS yang sama; belum dipasang |
| Nginx | VPS, menerima HTTPS dan meneruskan request ke backend |
| Certbot dan systemd timer | VPS, mengurus pembaruan sertifikat |

```text
Browser -> Frontend statis [direncanakan di Cloudflare Pages]
       -> HTTPS 203.175.11.25:443
                    |
                  Nginx
                    |
             HTTP 127.0.0.1:5000
                    |
                Backend Rust
                    |
               Supabase Cloud
                    ^
                    |
        Bot WhatsApp [deployment berikutnya]
```

Bot proyek ini mencatat pembayaran melalui Supabase. Proses bot dikelola terpisah dari proses backend meskipun nantinya berada pada mesin yang sama.

### Paket yang dibeli

| Item | Pilihan saat pembelian |
| --- | --- |
| Penyedia | Rumahweb |
| Paket | VPS Rumahweb M |
| Harga yang ditampilkan | Rp120.000 per bulan |
| CPU | 1 vCPU |
| RAM | 2 GB |
| Disk | 40 GB |
| Periode tagihan | 1 bulan |
| OS awal | AlmaLinux 8.9 x86_64 |

Harga tersebut adalah catatan saat pembelian, bukan jaminan harga atau total tagihan berikutnya.

Kebutuhan awal diperkirakan di bawah 200 pengguna. Paket ini dipilih sebagai kapasitas awal backend dan bot, sementara database berada di Supabase. Jumlah pengguna saja belum menentukan kapasitas: akses bersamaan, polling, dan query juga berpengaruh. Belum dilakukan pengujian beban untuk memastikan batasnya.

Sempat dipertimbangkan bot tetap di PC, tetapi keputusan akhirnya adalah VPS agar tidak bergantung pada PC menyala. Instalasi bot belum selesai pada titik akhir modul.

AlmaLinux dipertahankan karena dapat menjalankan Rust, Nginx, dan systemd. Reinstall Ubuntu tidak diperlukan. Perintah paket AlmaLinux memakai `dnf`, berbeda dengan banyak tutorial Ubuntu yang memakai `apt`. Reinstall OS dapat menghapus data server.

## 2. Hostname, IP, domain, dan password

Hostname yang digunakan adalah `vps.ogi.internal`. IP publik dari dashboard adalah `203.175.11.25`.

| Istilah | Fungsi |
| --- | --- |
| Hostname | Nama pengenal mesin |
| IP publik | Alamat VPS yang dapat dituju melalui internet |
| Domain publik | Nama DNS yang dapat diarahkan ke IP; belum dibeli |
| Subdomain api | Pilihan alamat API jika nanti memakai domain sendiri |

Mengisi hostname tidak otomatis membuat domain publik. `vps.ogi.internal` tidak dipakai sebagai alamat API browser pelanggan. Contoh alamat `10.x.x.x` yang sempat dibahas adalah IP privat; praktik ini memakai IP publik VPS.

Password dashboard Rumahweb dan password Linux `root` berbeda fungsi. Password root ditemukan/dikelola melalui panel VPS, lalu diganti pada **Settings > Change Password**. Kolom `root` adalah nama pengguna, sedangkan kolom password baru menetapkan kredensial server.

Menu SSH Keys menyediakan autentikasi dengan kunci. Pada praktik ini login dilakukan dengan password; membuat SSH key belum menjadi syarat langkah tersebut.

## 3. Login SSH dan membaca terminal

Di **CMD Windows**:

```cmd
ssh root@203.175.11.25
```

`ssh` membuka koneksi terenkripsi, `root` adalah pengguna yang dituju, dan angka setelah `@` adalah IP VPS. Karakter password tidak ditampilkan saat diketik; ini normal.

Login berhasil ketika prompt berubah menjadi `[root@vps ~]#`.

| Prompt | Makna |
| --- | --- |
| `C:\Users\NITRO>` | CMD di PC Windows |
| `[root@vps ~]#` | VPS sebagai root |
| `[ogi@vps ~]$` | VPS sebagai pengguna aplikasi |
| `[ogi@vps backend]$` | Pengguna ogi berada di folder backend |
| `>` saat menempel blok | Shell menunggu kelanjutan masukan |
| `(END)` | Pager; tekan q untuk keluar |

Salin perintah tanpa teks prompt. Perintah `scp` dari PC dan perintah Linux pada VPS dijalankan pada tempat yang berbeda.

## 4. Pemeriksaan awal server

Sebagai root di VPS:

```bash
cat /etc/os-release
uname -m
free -h
df -h /
```

Hasil awal:

```text
OS             AlmaLinux 8.9 (Midnight Oncilla)
Arsitektur     x86_64
RAM terbaca    2.2 GiB
RAM tersedia   sekitar 1.9 GiB
Swap           255 MiB
Disk /         40 GB
Disk tersedia  sekitar 35 GB
```

Pembaruan dan dependensi yang digunakan dalam alur setup:

```bash
dnf upgrade --refresh -y
dnf install -y git curl gcc gcc-c++ make openssl-devel pkgconf-pkg-config tar xz
```

Paket-paket ini membantu mengambil kode dan membangun dependensi native, termasuk OpenSSL. Keluaran `Complete!` menandakan transaksi paket selesai. Versi OS sesudah pembaruan tidak dicatat ulang; versi 8.9 berasal dari pemeriksaan awal.

## 5. Pengguna aplikasi dan instalasi Rust

Sebagai root:

```bash
useradd -m -s /bin/bash ogi
mkdir -p /opt/ogi
chown ogi:ogi /opt/ogi
su - ogi
```

Langkah ini membuat pengguna aplikasi dan home directory, menyiapkan lokasi aplikasi, lalu beralih ke `ogi`. Perintah tersebut belum menetapkan password login ogi; perpindahan dilakukan melalui root.

### Kendala unduhan Rust

Percobaan awal:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o rustup-init.sh
```

Gagal dengan `curl: (52) Empty reply from server`. Percobaan berikut berhasil:

```bash
curl -4 --http1.1 --proto '=https' --tlsv1.2 \
  --connect-timeout 20 --max-time 120 \
  -fSL https://sh.rustup.rs -o rustup-init.sh
```

Opsi `-4` memilih IPv4 dan `--http1.1` memilih HTTP/1.1. Keberhasilan ini menunjukkan jalur tersebut bekerja, tetapi tidak membuktikan semua gangguan pasti disebabkan IPv6.

Sebagai ogi, lanjutkan:

```bash
sh rustup-init.sh -y --profile minimal
source "$HOME/.cargo/env"
rustc --version
cargo --version
```

Versi yang dilaporkan pada praktik ini adalah `rustc 1.100.1` dan `cargo 1.100.1`. Rustc merupakan compiler; Cargo mengelola dependensi dan build. `source` membuat terminal mengenali lokasi instalasi.

## 6. Mengambil kode dan build backend

Repositori yang sudah dipisahkan:

- Frontend: https://github.com/jamaljml18/ogi-resto-fe-2
- Backend: https://github.com/jamaljml18/ogi-resto-be-2
- Bot: https://github.com/jamaljml18/ogi-resto-bot-2

Sebagai ogi, alur pengambilan kode dan build:

```bash
cd /opt/ogi
git clone https://github.com/jamaljml18/ogi-resto-be-2.git backend
cd /opt/ogi/backend
cargo build --release --locked -j 1
```

Jika folder sudah tersedia, gunakan folder tersebut; jangan mengulang clone ke folder berisi proyek.

- `--release` mengaktifkan optimasi produksi.
- `--locked` mengikuti Cargo.lock.
- `-j 1` membatasi pekerjaan build paralel untuk mengendalikan resource.

Hasil nyata:

```text
Compiling ogi-resto-backend v1.0.0 (/opt/ogi/backend)
Finished `release` profile [optimized] target(s) in 3m 59s
```

Binary berada di `/opt/ogi/backend/target/release/ogi-resto-backend`. Selesai build belum berarti program berjalan sebagai layanan.

## 7. Mengunggah environment

Kode diambil dari GitHub, sedangkan `.env` dikirim terpisah. Di **CMD Windows**:

```cmd
scp "E:\Antigravity\Catering\5\backend\.env" root@203.175.11.25:/opt/ogi/backend/.env
```

Keluaran `100%` menunjukkan transfer selesai. Percobaan SSH sesudahnya sempat `Permission denied`; kegagalan autentikasi berikutnya tidak membatalkan transfer yang telah berhasil.

Sebagai root di VPS:

```bash
chown ogi:ogi /opt/ogi/backend/.env
chmod 600 /opt/ogi/backend/.env
ls -l /opt/ogi/backend/.env
```

Izin yang diharapkan `-rw-------`, pemilik ogi. Jangan memasukkan isi .env, private key, atau password ke Git dan dokumentasi. Gunakan .env.example sebagai template.

Backend membaca .env dari working directory, sehingga lokasi menjalankan program dan WorkingDirectory systemd harus benar.

## 8. Pengujian backend

Sebagai ogi:

```bash
cd /opt/ogi/backend
./target/release/ogi-resto-backend
```

Hasil:

```text
[Database] Menggunakan koneksi Supabase Cloud PostgreSQL.
[Backend Server Rust] Berjalan pada http://localhost:5000
```

Dari sesi SSH lain:

```bash
curl -fsS http://127.0.0.1:5000/api/health
curl -fsS 'http://127.0.0.1:5000/api/menu?day=Senin'
```

Health mengembalikan JSON `"status":"ok"`. Menu mengembalikan data nyata dari Supabase. Respons menu memberi bukti akses database; health terutama membuktikan API merespons.

Menekan Ctrl+C pada proses manual menghentikan aplikasi. Pesan `Menerima sinyal berhenti, menutup server...` menunjukkan penghentian yang ditangani program. Agar tetap berjalan setelah terminal ditutup, gunakan systemd.

## 9. Backend sebagai layanan systemd

Hentikan proses manual dengan Ctrl+C supaya port tidak dipakai dua proses. Jika berada di ogi melalui `su - ogi`, gunakan `exit` untuk kembali ke root.

Sebagai root, buat layanan:

```bash
cat > /etc/systemd/system/ogi-backend.service <<'EOF'
[Unit]
Description=Ogi Resto Rust Backend
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User=ogi
Group=ogi
WorkingDirectory=/opt/ogi/backend
ExecStart=/opt/ogi/backend/target/release/ogi-resto-backend
Restart=on-failure
RestartSec=5
KillSignal=SIGINT
TimeoutStopSec=30
NoNewPrivileges=true
PrivateTmp=true
UMask=0077

[Install]
WantedBy=multi-user.target
EOF
```

Penutup `EOF` harus berdiri sendiri. Tanda `>` selama memasukkan blok berarti shell menunggu penutup, bukan error.

```bash
systemctl daemon-reload
systemctl enable --now ogi-backend
systemctl status ogi-backend --no-pager -l
curl -fsS http://127.0.0.1:5000/api/health
```

Hasil nyata menunjukkan `enabled`, `active (running)`, dan RAM sekitar `2.4M`. Angka RAM ini pengamatan saat itu, bukan penggunaan maksimum ketika ramai.

`enabled` membuat layanan dimulai saat boot. `Restart=on-failure` membantu memulai ulang ketika proses gagal. `KillSignal=SIGINT` menyesuaikan penghentian dengan sinyal yang ditangani aplikasi.

## 10. Nginx dan validasi sertifikat

Sebagai root:

```bash
dnf install -y nginx
nginx -t
systemctl enable --now nginx
curl -I http://127.0.0.1
```

Hasil pemeriksaan konfigurasi sukses dan respons `HTTP/1.1 200 OK`, dengan Nginx `1.14.1`. Halaman default ini membuktikan Nginx menjawab HTTP, belum membuktikan API tersedia melalui HTTPS.

Pemeriksaan lingkungan:

```bash
systemctl is-active firewalld
getenforce
```

Hasilnya `inactive` dan `Disabled`. Ini kondisi yang ditemukan, bukan instruksi mematikan firewall/SELinux. Pembatasan akses jaringan belum diselesaikan dalam perjalanan ini.

### HTTP challenge untuk sertifikat IP

Dipilih HTTPS langsung pada IP publik agar tidak harus membeli domain dahulu. Sertifikat IP yang diterbitkan dalam praktik ini berumur pendek, sehingga renewal otomatis menjadi bagian penting setup.

```bash
mkdir -p /var/www/letsencrypt/.well-known/acme-challenge
```

Sebelum sertifikat tersedia, konfigurasi HTTP minimal untuk mengulang tahap validasi dapat ditulis seperti berikut:

```bash
cat > /etc/nginx/conf.d/ogi-api.conf <<'EOF'
server {
    listen 80;
    server_name 203.175.11.25;

    location ^~ /.well-known/acme-challenge/ {
        root /var/www/letsencrypt;
        default_type text/plain;
        try_files $uri =404;
    }

    location / {
        return 404;
    }
}
EOF
nginx -t
systemctl reload nginx
printf 'ogi-ready\n' > /var/www/letsencrypt/.well-known/acme-challenge/check
```

Ini konfigurasi awal minimal yang disusun untuk pembelajaran. Konfigurasi akhir HTTPS berada di bab 13. Jangan mengganti konfigurasi HTTPS yang sudah aktif dengan konfigurasi awal ini.

Buka dari browser PC:

```text
http://203.175.11.25/.well-known/acme-challenge/check
```

Atau jalankan di terminal:

```bash
curl -fsS http://203.175.11.25/.well-known/acme-challenge/check
```

Hasil yang diharapkan `ogi-ready`. Pada percobaan awal URL ditempel langsung ke Bash sehingga muncul `No such file or directory`. Bash tidak otomatis membuka URL; gunakan browser atau curl.

Let’s Encrypt perlu mengakses challenge dari internet. Pengujian browser PC membantu memeriksa akses publik tersebut.

## 11. Certbot dan kendala jaringan

Sebagai root:

```bash
dnf install -y python3.12 python3.12-pip
python3.12 -m venv /opt/certbot
```

Percobaan memperbarui pip:

```bash
/opt/certbot/bin/pip install --upgrade pip
```

Mengalami `ReadTimeoutError` ke pypi.org. Timeout dinaikkan sampai 120 detik, tetapi itu hanya memperpanjang waktu menunggu ketika koneksi tetap bermasalah.

Pengujian IPv4 berhasil:

```bash
curl -4 -I --connect-timeout 10 --max-time 20 https://pypi.org/simple/pip/
```

Respons `HTTP/2 200` menunjukkan endpoint bisa dicapai melalui jalur tersebut. Solusi instalasi yang digunakan memaksa IPv4 pada proses pip tanpa mematikan verifikasi TLS:

```bash
/opt/certbot/bin/python - <<'PY'
import runpy
import socket
import sys
from pip._vendor.urllib3.util import connection

connection.allowed_gai_family = lambda: socket.AF_INET
sys.argv = [
    'pip', 'install', 'certbot>=5.4',
    '--timeout', '30', '--retries', '1',
    '--disable-pip-version-check',
]
runpy.run_module('pip', run_name='__main__')
PY
/opt/certbot/bin/certbot --version
```

Hasil versi: `certbot 5.10.0`. Update pip bukan syarat mutlak bila pip yang tersedia berhasil memasang versi Certbot yang dibutuhkan.

Potongan Python memakai internal pip/urllib3 sebagai workaround lingkungan ini. Evaluasi kembali jika struktur dependensi berubah pada pembaruan berikutnya.

### Timeout ke layanan penerbit sertifikat

Certbot biasa kemudian mengalami:

```text
requests.exceptions.ReadTimeout:
HTTPSConnectionPool(host='acme-v02.api.letsencrypt.org', port=443)
```

Dibuat wrapper IPv4 untuk penerbitan sekaligus renewal:

```bash
cat > /usr/local/sbin/certbot-ipv4 <<'EOF'
#!/opt/certbot/bin/python
import socket
import sys
import urllib3.util.connection

urllib3.util.connection.allowed_gai_family = lambda: socket.AF_INET

from certbot.main import main

sys.exit(main())
EOF
chmod 755 /usr/local/sbin/certbot-ipv4
```

Perubahan hanya berlaku pada proses tersebut. Tidak dilakukan penonaktifan IPv6 seluruh sistem atau pengabaian pemeriksaan sertifikat HTTPS.

## 12. Penerbitan sertifikat IP

Sebagai root:

```bash
/usr/local/sbin/certbot-ipv4 certonly \
  --webroot \
  --webroot-path /var/www/letsencrypt \
  --ip-address 203.175.11.25 \
  --preferred-profile shortlived \
  --cert-name ogi-api-ip
```

| Opsi | Fungsi |
| --- | --- |
| certonly | Mendapatkan sertifikat; Nginx dikonfigurasi terpisah |
| webroot | Menggunakan berkas challenge pada folder web |
| webroot-path | Lokasi folder challenge |
| ip-address | IP yang dicantumkan dalam sertifikat |
| preferred-profile shortlived | Meminta profil sertifikat berumur pendek |
| cert-name | Nama lokal kumpulan berkas sertifikat |

Pertanyaan interaktif:

1. Masukkan alamat email aktif atau ikuti opsi yang diberikan Certbot.
2. Baca ketentuan layanan, kemudian jawab Y jika menyetujui.
3. Berbagi email dengan EFF bersifat opsional; pada praktik ini dijawab N.

Jawab hanya saat pertanyaan tampil. Jika Certbot sudah gagal dan prompt root kembali, mengetik `y` dianggap sebagai perintah Linux dan menghasilkan `command not found`.

Hasil sukses:

```text
Account registered.
Requesting a certificate for 203.175.11.25
Successfully received certificate.
Certificate is saved at: /etc/letsencrypt/live/ogi-api-ip/fullchain.pem
Key is saved at:         /etc/letsencrypt/live/ogi-api-ip/privkey.pem
This certificate expires on 2026-12-10.
```

Tanggal 10 Desember adalah kedaluwarsa sertifikat pertama, bukan tanggal tetap untuk semua renewal.

`CryptographyDeprecationWarning` tentang DSA berasal dari impor pustaka. Pada praktik ini tidak menghentikan penerbitan, dan tidak membuktikan sertifikat yang terbit memakai DSA.

## 13. Mengaktifkan HTTPS

Setelah berkas sertifikat tersedia, tulis konfigurasi akhir sebagai root:

```bash
cat > /etc/nginx/conf.d/ogi-api.conf <<'EOF'
server {
    listen 80;
    server_name 203.175.11.25;

    location ^~ /.well-known/acme-challenge/ {
        root /var/www/letsencrypt;
        default_type text/plain;
        try_files $uri =404;
    }

    location / {
        return 301 https://203.175.11.25$request_uri;
    }
}

server {
    listen 443 ssl;
    server_name 203.175.11.25;

    ssl_certificate /etc/letsencrypt/live/ogi-api-ip/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/ogi-api-ip/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;
    client_max_body_size 1m;

    location /api/ {
        proxy_pass http://127.0.0.1:5000;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    location / {
        return 404;
    }
}
EOF
nginx -t
systemctl reload nginx
curl -fsS https://203.175.11.25/api/health
```

Pengujian dilakukan tanpa `-k`, agar verifikasi sertifikat tetap aktif.

Alur sekarang adalah HTTPS port 443 -> Nginx -> HTTP loopback port 5000 -> backend Rust. Tidak ada slash setelah `5000` pada proxy_pass sehingga path `/api/` tetap diteruskan.

Root `/` mengembalikan 404 sesuai konfigurasi. Gunakan `/api/health` untuk pemeriksaan. Port 80 tetap melayani challenge untuk renewal; lokasi lain dialihkan ke HTTPS.

## 14. Renewal otomatis dan pengujian

Disiapkan tiga komponen: deploy hook, layanan renewal, dan timer. Semua perintah pada bab ini dijalankan sebagai root.

### 14.1 Hook reload Nginx

```bash
mkdir -p /etc/letsencrypt/renewal-hooks/deploy
cat > /etc/letsencrypt/renewal-hooks/deploy/reload-nginx <<'EOF'
#!/bin/sh
set -eu
/usr/sbin/nginx -t
/usr/bin/systemctl reload nginx
EOF
chmod 755 /etc/letsencrypt/renewal-hooks/deploy/reload-nginx
```

Hook memeriksa konfigurasi sebelum Nginx memuat sertifikat baru. `set -e` menghentikan script jika pemeriksaan gagal.

### 14.2 Layanan renewal

```bash
cat > /etc/systemd/system/ogi-certbot-renew.service <<'EOF'
[Unit]
Description=Renew Ogi Resto HTTPS certificate
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/certbot-ipv4 renew --cert-name ogi-api-ip --quiet
EOF
```

Wrapper IPv4 digunakan kembali supaya cara koneksi sama dengan penerbitan yang berhasil.

### 14.3 Timer dua kali sehari

```bash
cat > /etc/systemd/system/ogi-certbot-renew.timer <<'EOF'
[Unit]
Description=Check Ogi Resto certificate twice daily

[Timer]
OnCalendar=*-*-* 00,12:00:00
RandomizedDelaySec=1800
Persistent=true
Unit=ogi-certbot-renew.service

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --now ogi-certbot-renew.timer
```

Timer memeriksa sekitar pukul 00.00 dan 12.00 menurut zona waktu server, dengan penundaan acak sampai 30 menit. Keluaran praktik ini memakai WIB.

`Persistent=true` membantu menjalankan pemeriksaan yang terlewat ketika timer tidak aktif. Pemeriksaan dua kali sehari tidak berarti menerbitkan sertifikat dua kali sehari. Certbot menentukan apakah renewal sudah diperlukan.

### 14.4 Simulasi dan hasil nyata

```bash
/usr/local/sbin/certbot-ipv4 renew \
  --cert-name ogi-api-ip \
  --dry-run \
  --run-deploy-hooks
systemctl list-timers --all ogi-certbot-renew.timer --no-pager
```

Dry run menguji renewal dengan lingkungan pengujian. Opsi run-deploy-hooks juga memeriksa hook reload.

Keluaran yang dibagikan:

```text
Simulating renewal of an existing certificate for 203.175.11.25
Hook 'deploy-hook' ran with error output:
 nginx: the configuration file /etc/nginx/nginx.conf syntax is ok
 nginx: configuration file /etc/nginx/nginx.conf test is successful

Congratulations, all simulated renewals succeeded:
  /etc/letsencrypt/live/ogi-api-ip/fullchain.pem (success)
```

Walaupun berlabel `error output`, isi pesan Nginx menyatakan sukses. Nginx menulis hasil pemeriksaan tersebut ke stderr sehingga Certbot menampilkannya pada bagian itu. Pada hasil ini tidak terlihat kegagalan renewal.

Jadwal berikutnya tercatat:

```text
Fri 2026-12-04 12:27:32 WIB
ogi-certbot-renew.timer
```

Kolom LAST `n/a` wajar untuk timer baru yang belum menjalankan jadwal pertama. Simulasi sebelumnya dilakukan manual. Jika muncul `(END)`, tekan **q** untuk keluar dari pager.

**Bukti akhir:** simulasi berhasil dan timer mempunyai jadwal. Renewal produksi otomatis berikutnya belum terjadi pada saat catatan dibuat; hasilnya nanti bisa diperiksa melalui journal.

## 15. Panduan perawatan

Bagian ini untuk pemakaian berikutnya, bukan catatan bahwa semua perintah berikut sudah dijalankan.

### Memeriksa layanan dan koneksi

Sebagai root:

```bash
systemctl status ogi-backend --no-pager -l
journalctl -u ogi-backend -n 100 --no-pager
curl -fsS http://127.0.0.1:5000/api/health
curl -fsS https://203.175.11.25/api/health
```

Jika lokal berhasil tetapi publik gagal, fokuskan pemeriksaan pada Nginx, sertifikat, atau jaringan. Health yang berhasil saja tidak menguji seluruh fitur transaksi.

Untuk mengikuti log langsung:

```bash
journalctl -u ogi-backend -f
```

Ctrl+C menghentikan pembacaan log ini, bukan layanan backend.

### Mengubah .env backend

Edit berkas di VPS atau unggah ulang dari PC dengan scp seperti bab 7. Jika upload memakai root, atur kembali kepemilikan:

```bash
chown ogi:ogi /opt/ogi/backend/.env
chmod 600 /opt/ogi/backend/.env
systemctl restart ogi-backend
systemctl status ogi-backend --no-pager -l
curl -fsS http://127.0.0.1:5000/api/health
```

Backend membaca environment saat mulai, sehingga mengubah berkas saja belum mengubah proses yang berjalan. Perubahan nilai environment backend umumnya tidak memerlukan build ulang.

### Memperbarui kode backend

Periksa kebutuhan migrasi dan perubahan versi dahulu. Sebagai ogi:

```bash
cd /opt/ogi/backend
git status --short
git pull --ff-only
source "$HOME/.cargo/env"
cargo build --release --locked -j 1
```

Jika terdapat perubahan lokal atau pull/build gagal, selesaikan penyebabnya sebelum melanjutkan. Setelah build berhasil, sebagai root:

```bash
systemctl restart ogi-backend
systemctl status ogi-backend --no-pager -l
curl -fsS https://203.175.11.25/api/health
```

Ini alur pembaruan sederhana dengan restart, bukan deployment tanpa jeda atau sistem rollback otomatis. Migrasi database, bila dibutuhkan rilis baru, tetap harus ditangani sesuai petunjuk perubahan.

### Memeriksa sertifikat dan renewal

```bash
systemctl list-timers --all ogi-certbot-renew.timer --no-pager
journalctl -u ogi-certbot-renew.service -n 100 --no-pager
/usr/local/sbin/certbot-ipv4 certificates
```

Jika renewal gagal, periksa log. Keberadaan berkas sertifikat lama belum membuktikan sertifikat masih berlaku.

### Kamus singkat

| Istilah/perintah | Makna |
| --- | --- |
| SSH | Akses terminal server melalui koneksi terenkripsi |
| SCP | Mengirim berkas melalui SSH |
| root | Pengguna administrasi Linux |
| chown | Mengubah pemilik berkas/folder |
| chmod | Mengatur izin akses |
| build | Mengubah source menjadi program yang bisa dijalankan |
| systemd | Pengelola layanan dan jadwal sistem |
| daemon-reload | Memuat ulang definisi unit systemd |
| enable | Mengaktifkan unit untuk mulai otomatis |
| restart | Menghentikan lalu memulai ulang layanan |
| reverse proxy | Perantara yang meneruskan request ke aplikasi |
| TLS/HTTPS | Enkripsi dan autentikasi koneksi HTTP |
| ACME challenge | Pembuktian kendali alamat untuk penerbitan sertifikat |
| deploy hook | Perintah sesudah sertifikat berhasil diperbarui |
| stderr | Saluran keluaran diagnostik; tidak selalu berarti proses gagal |

## 16. Ringkasan masalah, status akhir, dan referensi
17. Menutup SSH dan memperbarui backend melalui GitHub

### Masalah dan pelajaran

| Gejala | Penyelesaian/pemahaman |
| --- | --- |
| Bingung password SSH | Gunakan password root VPS, bukan otomatis password dashboard |
| Curl error 52 | Percobaan IPv4 dan HTTP/1.1 berhasil |
| Banyak baris Compiling | Tunggu hasil akhir Finished release |
| SCP berhasil, SSH berikut gagal | Transfer dan autentikasi berikutnya adalah langkah terpisah |
| Ctrl+C menghentikan backend | Proses manual diubah menjadi layanan systemd |
| URL dianggap file | Gunakan browser atau curl |
| Pip berulang timeout | Uji jalur IPv4; gunakan workaround proses IPv4 |
| Certbot timeout ACME | Wrapper certbot-ipv4 berhasil dipakai |
| y: command not found | Jawab ketika pertanyaan Certbot masih aktif |
| Peringatan DSA | Nilai hasil akhir; pada praktik ini penerbitan tetap berhasil |
| Hook error output tetapi syntax is ok | Pesan sukses Nginx berada di stderr |
| Terminal menunjukkan END | Tekan q untuk keluar dari pager |

Build selesai, proses hidup, database terbaca, HTTPS valid, dan renewal sukses adalah pemeriksaan berbeda. Keberhasilan satu tahap tidak menggantikan tahap lainnya.

### Sudah dibuktikan

- Login SSH dan pengguna aplikasi ogi tersedia.
- Build release backend berhasil.
- Backend mengakses data Supabase.
- Layanan ogi-backend aktif dan enabled.
- Nginx berjalan dan konfigurasi lolos pemeriksaan.
- Sertifikat IP berhasil diterbitkan; API dapat diakses dengan HTTPS.
- Simulasi renewal beserta deploy hook berhasil.
- Timer renewal mempunyai jadwal berikutnya.

### Belum selesai pada akhir perjalanan ini

1. **Frontend Cloudflare Pages.** Nilai API untuk build produksi direncanakan:

   ```dotenv
   NEXT_PUBLIC_API_URL=https://203.175.11.25/api
   ```

   Frontend memakai static export. Perubahan variabel publik tersebut memerlukan build dan deploy baru karena nilainya tertanam dalam hasil build.

2. **Bot WhatsApp pada VPS.** Masih perlu instalasi Node/dependensi, konfigurasi, pairing akun, serta layanan agar berjalan terus. Bot tidak otomatis aktif hanya karena backend Rust sudah berjalan.

3. **Pembatasan akses port produksi.** Firewalld teramati tidak aktif. Backend mendengarkan semua interface meskipun log menulis localhost. Pemakaian loopback oleh Nginx tidak otomatis menutup akses publik port 5000. Pembatasan ini perlu ditinjau sambil mempertahankan SSH, HTTP challenge, dan HTTPS.

4. **Pemantauan, backup, dan pengujian beban.** Belum ada bukti backup/pemulihan lengkap atau uji 200 pengguna bersamaan. Renewal terjadwal perlu dipantau setelah waktunya tiba.

Status berhasil di sini berarti backend dan jalur HTTPS telah diuji, bukan pernyataan bahwa seluruh aspek produksi sudah diaudit.

### Peta berkas VPS

| Lokasi | Peran |
| --- | --- |
| /opt/ogi/backend | Source dan working directory backend |
| /opt/ogi/backend/.env | Konfigurasi privat |
| /opt/ogi/backend/target/release/ogi-resto-backend | Binary produksi |
| /etc/systemd/system/ogi-backend.service | Layanan backend |
| /etc/nginx/conf.d/ogi-api.conf | Reverse proxy dan HTTPS |
| /var/www/letsencrypt | Webroot challenge |
| /opt/certbot | Virtual environment Certbot |
| /usr/local/sbin/certbot-ipv4 | Wrapper koneksi IPv4 |
| /etc/letsencrypt/live/ogi-api-ip/fullchain.pem | Sertifikat dan chain |
| /etc/letsencrypt/live/ogi-api-ip/privkey.pem | Private key, jangan dibagikan |
| /etc/letsencrypt/renewal/ogi-api-ip.conf | Konfigurasi renewal dari Certbot |
| /etc/letsencrypt/renewal-hooks/deploy/reload-nginx | Hook reload Nginx |
| /etc/systemd/system/ogi-certbot-renew.service | Perintah renewal |
| /etc/systemd/system/ogi-certbot-renew.timer | Jadwal renewal |
| /var/log/letsencrypt/letsencrypt.log | Log Certbot |

### Dokumentasi proyek

- [README backend](../../README.md)
- [Arsitektur backend/frontend](../../docs/ARCHITECTURE.md)
- [README frontend](https://github.com/jamaljml18/ogi-resto-fe-2/blob/main/README.md)
- [README bot](https://github.com/jamaljml18/ogi-resto-bot-2/blob/main/README.md)

### Bacaan resmi lanjutan

Tautan ini untuk pendalaman. Hasil praktik dalam modul berasal dari sesi yang dicatat; versi paket dan tampilan penyedia dapat berubah.

- [Panduan AlmaLinux setelah instalasi](https://wiki.almalinux.org/documentation/after-installation-guide.html)
- [Instalasi Rust](https://www.rust-lang.org/tools/install)
- [Layanan systemd](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html)
- [HTTPS pada Nginx](https://nginx.org/en/docs/http/configuring_https_servers.html)
- [Penggunaan dan renewal Certbot](https://eff-certbot.readthedocs.io/en/stable/using.html)
- [Sertifikat IP dan masa berlaku pendek Let’s Encrypt](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability/)
- [Certbot untuk sertifikat IP](https://letsencrypt.org/2026/03/11/shorter-certs-certbot/)
- [Static Next.js pada Cloudflare Pages](https://developers.cloudflare.com/pages/framework-guides/nextjs/deploy-a-static-nextjs-site/)

---

**Batas pencatatan:** simulasi renewal sukses dan timer menampilkan jadwal berikutnya pada 4 Desember 2026. Panduan perawatan dan pekerjaan berikutnya disediakan untuk pembelajaran, bukan klaim bahwa langkah tersebut sudah dijalankan.
## 17. Menutup SSH dan memperbarui backend melalui GitHub

Bab ini adalah panduan operasional setelah setup berhasil. Perintah pembaruan berikut dijalankan ketika ada perubahan kode, bukan sebagai pengulangan instalasi awal.

### 17.1 Apakah CMD atau koneksi SSH boleh ditutup?

Boleh. Backend sudah dikelola oleh systemd, sehingga prosesnya tetap berjalan ketika sesi SSH terputus atau jendela CMD ditutup. Nginx dan timer renewal juga berjalan sebagai layanan sistem.

Untuk keluar dari sesi SSH:

```bash
exit
```

Jika masih berada pada pengguna ogi melalui `su - ogi`, perintah exit pertama kembali ke root. Jalankan exit sekali lagi untuk menutup koneksi SSH dan kembali ke CMD Windows.

Menutup SSH berbeda dengan mematikan VPS. Jangan memakai perintah shutdown atau menghentikan VPS dari dashboard jika aplikasi ingin tetap berjalan.

### 17.2 Gambaran alur pembaruan

```text
Edit kode di PC
      |
Commit dan push ke GitHub
      |
Login SSH ke VPS
      |
Git pull sebagai ogi
      |
Build release berhasil
      |
Restart layanan sebagai root
      |
Periksa status dan health API
```

Git push mengirim commit dari PC ke GitHub. Git pull mengambil commit dari GitHub ke folder kode di VPS. Pull saja belum memperbarui program Rust yang sedang berjalan: kode perlu dibangun dan layanan perlu dimulai ulang.

### 17.3 Langkah 1: kirim perubahan dari PC

Di PowerShell Windows:

```powershell
cd E:\Antigravity\Catering\5\backend
git status
git diff
git add .
git diff --cached --stat
git commit -m "Jelaskan perubahan backend"
git push
```

Periksa perubahan sebelum commit dan pastikan hanya berkas yang memang ingin diterbitkan yang ikut. Berkas rahasia seperti .env tidak boleh masuk commit. Jalankan pemeriksaan atau pengujian proyek yang sesuai dengan perubahan sebelum mengirimnya.

Perintah ini berlaku untuk repositori backend. Frontend dan bot memiliki repositori serta alur deployment masing-masing.

### 17.4 Langkah 2: login kembali ke VPS

Dari CMD atau PowerShell Windows:

```text
ssh root@203.175.11.25
```

Masukkan password root saat diminta. Setelah muncul prompt root VPS, beralih ke pengguna aplikasi:

```bash
su - ogi
cd /opt/ogi/backend
```

### 17.5 Langkah 3: ambil kode dan build sebagai ogi

```bash
git status --short
git pull --ff-only
source "$HOME/.cargo/env"
cargo build --release --locked -j 1
```

Jika git status menunjukkan perubahan lokal yang belum dipahami, periksa dahulu sebelum pull. Opsi `--ff-only` menghentikan pull jika riwayat memerlukan merge; jangan memaksa reset atau menghapus perubahan lokal untuk melewati masalah tersebut.

Jika pull gagal, hentikan alur dan selesaikan penyebabnya. Jika build gagal, jangan melanjutkan restart. Lanjutkan hanya setelah muncul hasil build release yang sukses.

Bila rilis membutuhkan migrasi database, ikuti urutan migrasi yang dijelaskan pada perubahan tersebut. Git pull tidak otomatis menjalankan migrasi Supabase.

### 17.6 Langkah 4: restart sebagai root dan verifikasi

Setelah build berhasil, keluar dari sesi ogi untuk kembali ke root:

```bash
exit
systemctl restart ogi-backend
systemctl status ogi-backend --no-pager -l
curl -fsS http://127.0.0.1:5000/api/health
curl -fsS https://203.175.11.25/api/health
```

Hasil dasar yang diharapkan adalah `active (running)` dan respons JSON dengan `"status":"ok"`. Setelah itu, periksa fitur yang berubah; health endpoint belum memverifikasi seluruh fungsi aplikasi.

Jika layanan gagal berjalan, lihat log:

```bash
journalctl -u ogi-backend -n 100 --no-pager
```

Alur ini memakai restart singkat, sehingga bukan deployment tanpa jeda. Tidak ada rollback otomatis pada konfigurasi sekarang.

### 17.7 Jika yang berubah hanya .env

Environment tidak ikut diperbarui melalui git pull. Edit berkas pada VPS atau unggah ulang dari PC menggunakan SCP sebagaimana bab 7, lalu sebagai root:

```bash
chown ogi:ogi /opt/ogi/backend/.env
chmod 600 /opt/ogi/backend/.env
systemctl restart ogi-backend
systemctl status ogi-backend --no-pager -l
curl -fsS https://203.175.11.25/api/health
```

Perubahan nilai .env backend umumnya cukup diikuti restart tanpa build ulang. Ini berbeda dengan variabel publik frontend statis yang tertanam saat build dan memerlukan build/deploy frontend baru.

### 17.8 Apa yang perlu diulang?

| Perubahan | Tindakan utama |
| --- | --- |
| Kode Rust backend | Push, pull, build, restart, periksa fitur |
| Nilai .env backend | Perbarui berkas di VPS, restart, periksa |
| Skema database | Jalankan migrasi sesuai petunjuk rilis |
| Konfigurasi Nginx | Ubah konfigurasi, nginx -t, lalu reload jika valid |
| Kode frontend | Build dan deploy melalui layanan frontend |
| Kode bot | Perbarui repositori bot dan prosesnya secara terpisah |

Nginx, Rust, systemd, dan HTTPS tidak perlu dipasang ulang setiap kali kode backend diperbarui. Sertifikat tetap diperiksa oleh timer renewal yang sudah disiapkan.
