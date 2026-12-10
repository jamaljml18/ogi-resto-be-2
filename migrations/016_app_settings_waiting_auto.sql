-- ============================================================================
-- MIGRATION 016: Pengaturan Konfirmasi Otomatis Menunggu Pembayaran
-- ============================================================================
-- Menyimpan pengaturan aplikasi di tabel key-value public.app_settings.
-- Default `waiting_payment_auto_confirm` adalah `false` (konfirmasi manual / Bot WA).
-- Jika admin mengaktifkannya (`true`), pesanan Cash/Transfer baru langsung
-- dikonfirmasi otomatis masuk ke `orders` tanpa harus menunggu Bot WA.
-- ============================================================================

CREATE TABLE IF NOT EXISTS public.app_settings (
  key VARCHAR(100) PRIMARY KEY,
  value JSONB NOT NULL DEFAULT '{}'::jsonb,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_by VARCHAR(255) NOT NULL DEFAULT 'system'
);

ALTER TABLE public.app_settings ENABLE ROW LEVEL SECURITY;

REVOKE ALL ON TABLE public.app_settings FROM anon, authenticated;
GRANT ALL ON TABLE public.app_settings TO service_role;

DROP POLICY IF EXISTS "Service role full access app_settings" ON public.app_settings;
CREATE POLICY "Service role full access app_settings"
  ON public.app_settings
  FOR ALL
  TO service_role
  USING (true)
  WITH CHECK (true);

INSERT INTO public.app_settings (key, value, updated_by)
VALUES (
  'waiting_payment_auto_confirm',
  '{"enabled": false}'::jsonb,
  'migration_016'
)
ON CONFLICT (key) DO NOTHING;
