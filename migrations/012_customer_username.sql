-- 012: Tambah kolom username (nama pengguna) unik pada public.customers
-- agar pelanggan dapat login menggunakan email ATAU nama pengguna (tetap diverifikasi
-- lewat Supabase Auth, tanpa menyimpan password sendiri).
-- Jalankan setelah 009-011. Aman untuk data pelanggan lama (nullable).
BEGIN;

ALTER TABLE public.customers
  ADD COLUMN IF NOT EXISTS username VARCHAR(60);

CREATE UNIQUE INDEX IF NOT EXISTS uq_customers_username_lower
  ON public.customers (lower(btrim(username)))
  WHERE username IS NOT NULL AND char_length(btrim(username)) > 0;

NOTIFY pgrst, 'reload schema';
COMMIT;
