-- 014: Penetapan 11 divisi resmi Ogi Resto pada tabel public.divisions.
-- Jalankan setelah migrasi 009-013.
-- Bersifat non-destruktif dan idempoten:
-- - Tidak mengubah atau menghapus data pesanan, kasbon, atau profil pelanggan lama.
-- - Divisi di luar 11 divisi resmi dinonaktifkan (is_active = FALSE) agar tidak
--   muncul lagi pada dropdown pilihan divisi, namun tetap aman untuk audit historis.
-- - Penulisan kapitalisasi & urutan (sort_order) 11 divisi resmi diseragamkan.

BEGIN;

-- 1. Nonaktifkan seluruh divisi di luar 11 divisi resmi
UPDATE public.divisions
SET is_active = FALSE
WHERE lower(btrim(name)) NOT IN (
  'me',
  'production',
  'pmc',
  'pe',
  'quality',
  'hr',
  'bpm',
  'cotg',
  'minos',
  'logistic',
  'finance'
);

-- 2. Perbarui nama, status aktif, dan urutan untuk divisi resmi yang sudah ada
UPDATE public.divisions d
SET name = o.name,
    is_active = TRUE,
    sort_order = o.sort_order
FROM (
  VALUES
    ('ME', 10),
    ('Production', 20),
    ('PMC', 30),
    ('PE', 40),
    ('Quality', 50),
    ('HR', 60),
    ('BPM', 70),
    ('COTG', 80),
    ('Minos', 90),
    ('Logistic', 100),
    ('Finance', 110)
) AS o(name, sort_order)
WHERE lower(btrim(d.name)) = lower(o.name);

-- 3. Tambahkan divisi resmi yang belum ada di tabel
INSERT INTO public.divisions (name, is_active, sort_order)
SELECT o.name, TRUE, o.sort_order
FROM (
  VALUES
    ('ME', 10),
    ('Production', 20),
    ('PMC', 30),
    ('PE', 40),
    ('Quality', 50),
    ('HR', 60),
    ('BPM', 70),
    ('COTG', 80),
    ('Minos', 90),
    ('Logistic', 100),
    ('Finance', 110)
) AS o(name, sort_order)
WHERE NOT EXISTS (
  SELECT 1
  FROM public.divisions d
  WHERE lower(btrim(d.name)) = lower(o.name)
);

NOTIFY pgrst, 'reload schema';
COMMIT;
