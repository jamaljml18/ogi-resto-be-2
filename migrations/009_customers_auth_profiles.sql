-- 009: Akun pelanggan terverifikasi (Supabase Auth), profil pelanggan stabil,
-- daftar divisi terkelola, dan histori perubahan profil.
-- Jalankan setelah migrasi 001-008. Tidak mengubah atau menghapus data pesanan lama.
BEGIN;

-- 1. Daftar Divisi Terkelola
CREATE TABLE IF NOT EXISTS public.divisions (
  id BIGSERIAL PRIMARY KEY,
  name VARCHAR(255) NOT NULL CHECK (char_length(btrim(name)) > 0),
  is_active BOOLEAN NOT NULL DEFAULT TRUE,
  sort_order INTEGER NOT NULL DEFAULT 100,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_divisions_name_lower
  ON public.divisions (lower(btrim(name)));

INSERT INTO public.divisions (name, sort_order) VALUES
  ('BPM', 10),
  ('PRODUCTION', 20),
  ('IT', 30),
  ('GA', 40),
  ('TE', 50),
  ('EHS', 60),
  ('QAC', 70),
  ('QAA', 80),
  ('QAI', 90),
  ('HR', 100),
  ('ME', 110),
  ('WAREHOUSE', 120),
  ('COTG', 130),
  ('MINOS', 140)
ON CONFLICT DO NOTHING;

-- 2. Tabel Profil Pelanggan dengan customer_id UUID stabil (bukan nama sebagai PK)
CREATE TABLE IF NOT EXISTS public.customers (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  auth_user_id UUID NOT NULL UNIQUE,
  email VARCHAR(255) NOT NULL CHECK (char_length(btrim(email)) > 0),
  auth_provider VARCHAR(40) NOT NULL DEFAULT 'email',
  full_name VARCHAR(255) NOT NULL DEFAULT '',
  company VARCHAR(255) NOT NULL DEFAULT 'PT BMT',
  division VARCHAR(255) NOT NULL DEFAULT '',
  default_location VARCHAR(255) NOT NULL DEFAULT '',
  profile_completed BOOLEAN NOT NULL DEFAULT FALSE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_customers_email_lower
  ON public.customers (lower(btrim(email)));
CREATE INDEX IF NOT EXISTS idx_customers_company_division
  ON public.customers (company, division);

-- Pastikan perusahaan selalu dikanonisasi (misal PT Bright Mobile Telecommunication -> PT BMT)
DROP TRIGGER IF EXISTS canonicalize_company ON public.customers;
CREATE TRIGGER canonicalize_company BEFORE INSERT OR UPDATE ON public.customers
  FOR EACH ROW EXECUTE FUNCTION public.canonicalize_payment_company();

CREATE OR REPLACE FUNCTION public.touch_customer_updated_at()
RETURNS TRIGGER LANGUAGE plpgsql SET search_path = '' AS $$
BEGIN
  NEW.updated_at := clock_timestamp();
  RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS touch_customer_updated_at ON public.customers;
CREATE TRIGGER touch_customer_updated_at BEFORE UPDATE ON public.customers
  FOR EACH ROW EXECUTE FUNCTION public.touch_customer_updated_at();

-- 3. Riwayat Perubahan Profil (membedakan koreksi identitas vs perpindahan divisi/perusahaan)
CREATE TABLE IF NOT EXISTS public.customer_profile_history (
  id BIGSERIAL PRIMARY KEY,
  customer_id UUID NOT NULL REFERENCES public.customers(id) ON DELETE CASCADE,
  change_type VARCHAR(30) NOT NULL CHECK (change_type IN ('initial', 'correction', 'transfer')),
  before_full_name VARCHAR(255),
  after_full_name VARCHAR(255),
  before_company VARCHAR(255),
  after_company VARCHAR(255),
  before_division VARCHAR(255),
  after_division VARCHAR(255),
  changed_by VARCHAR(255) NOT NULL,
  changed_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_customer_profile_history_customer
  ON public.customer_profile_history (customer_id, changed_at DESC);

-- Keamanan RLS: seluruh akses dikendalikan oleh backend Rust (service_role)
ALTER TABLE public.divisions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.customers ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.customer_profile_history ENABLE ROW LEVEL SECURITY;

REVOKE ALL ON public.divisions, public.customers, public.customer_profile_history
  FROM PUBLIC, anon, authenticated;
REVOKE ALL ON SEQUENCE public.divisions_id_seq, public.customer_profile_history_id_seq
  FROM PUBLIC, anon, authenticated;

GRANT ALL ON public.divisions, public.customers, public.customer_profile_history
  TO service_role;
GRANT USAGE, SELECT ON SEQUENCE public.divisions_id_seq, public.customer_profile_history_id_seq
  TO service_role;

REVOKE ALL ON FUNCTION public.touch_customer_updated_at() FROM PUBLIC, anon, authenticated;
GRANT EXECUTE ON FUNCTION public.touch_customer_updated_at() TO service_role;

NOTIFY pgrst, 'reload schema';
COMMIT;
