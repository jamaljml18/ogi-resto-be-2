-- 011: Tabel pipeline Machine Learning tradisional (K-Means RFM, Item-CF, Implicit ALS)
-- serta pencatatan event rekomendasi tanpa menyimpan PII (hanya customer_id).
-- Jalankan setelah 009 & 010. Tidak mengubah data transaksi lama.
BEGIN;

-- 1. Metadata & Publikasi Atomik Tiap Eksekusi Model ML
CREATE TABLE IF NOT EXISTS public.ml_model_runs (
  run_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  model_type VARCHAR(40) NOT NULL CHECK (model_type IN ('rfm_kmeans', 'item_cf', 'implicit_als')),
  model_version VARCHAR(80) NOT NULL,
  status VARCHAR(20) NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'published', 'failed')),
  is_active BOOLEAN NOT NULL DEFAULT FALSE,
  is_synthetic BOOLEAN NOT NULL DEFAULT FALSE,
  analysis_start_date DATE,
  analysis_end_date DATE,
  cutoff_date DATE,
  metrics JSONB NOT NULL DEFAULT '{}'::jsonb,
  config JSONB NOT NULL DEFAULT '{}'::jsonb,
  error_message TEXT NOT NULL DEFAULT '',
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  published_at TIMESTAMPTZ
);

-- Hanya boleh ada 1 run aktif per model_type pada satu waktu
CREATE UNIQUE INDEX IF NOT EXISTS uq_ml_active_run_per_type
  ON public.ml_model_runs (model_type)
  WHERE is_active = TRUE;

-- Mencegah 2 job training tumpang tindih untuk model_type yang sama
CREATE UNIQUE INDEX IF NOT EXISTS uq_ml_running_job_per_type
  ON public.ml_model_runs (model_type)
  WHERE status = 'running';

-- 2. Hasil Segmentasi Pelanggan (K-Means RFM)
CREATE TABLE IF NOT EXISTS public.ml_customer_segments (
  id BIGSERIAL PRIMARY KEY,
  run_id UUID NOT NULL REFERENCES public.ml_model_runs(run_id) ON DELETE CASCADE,
  customer_id UUID NOT NULL REFERENCES public.customers(id) ON DELETE CASCADE,
  status VARCHAR(30) NOT NULL CHECK (status IN ('segmented', 'insufficient_data')),
  cluster_id INTEGER,
  segment_label VARCHAR(100) NOT NULL,
  recency_days INTEGER,
  frequency_orders INTEGER NOT NULL DEFAULT 0,
  monetary_total BIGINT NOT NULL DEFAULT 0,
  computed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  CONSTRAINT uq_ml_segment_run_customer UNIQUE (run_id, customer_id)
);

CREATE INDEX IF NOT EXISTS idx_ml_customer_segments_run_cluster
  ON public.ml_customer_segments (run_id, cluster_id);

-- 3. Ringkasan Karakteristik Tiap Segmen (dibaca langsung oleh Dashboard Admin)
CREATE TABLE IF NOT EXISTS public.ml_segment_summaries (
  id BIGSERIAL PRIMARY KEY,
  run_id UUID NOT NULL REFERENCES public.ml_model_runs(run_id) ON DELETE CASCADE,
  cluster_id INTEGER,
  segment_label VARCHAR(100) NOT NULL,
  customer_count INTEGER NOT NULL DEFAULT 0,
  avg_recency DOUBLE PRECISION,
  avg_frequency DOUBLE PRECISION NOT NULL DEFAULT 0,
  avg_monetary DOUBLE PRECISION NOT NULL DEFAULT 0,
  description TEXT NOT NULL DEFAULT '',
  CONSTRAINT uq_ml_summary_run_label UNIQUE (run_id, segment_label)
);

-- 4. Hasil Rekomendasi Menu Personal & Popular Baseline
CREATE TABLE IF NOT EXISTS public.ml_menu_recommendations (
  id BIGSERIAL PRIMARY KEY,
  run_id UUID NOT NULL REFERENCES public.ml_model_runs(run_id) ON DELETE CASCADE,
  customer_id UUID REFERENCES public.customers(id) ON DELETE CASCADE,
  menu_id VARCHAR(50) NOT NULL REFERENCES public.menus(id) ON DELETE CASCADE,
  rank INTEGER NOT NULL CHECK (rank >= 1),
  score DOUBLE PRECISION NOT NULL DEFAULT 0,
  source VARCHAR(40) NOT NULL CHECK (source IN ('item_cf', 'implicit_als', 'popular_baseline', 'new_menu_boost')),
  reason_code VARCHAR(50) NOT NULL DEFAULT 'popular',
  reason_text VARCHAR(255) NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_ml_recs_run_customer_rank
  ON public.ml_menu_recommendations (run_id, customer_id, rank);

CREATE INDEX IF NOT EXISTS idx_ml_recs_run_global_rank
  ON public.ml_menu_recommendations (run_id, rank)
  WHERE customer_id IS NULL;

-- 5. Ringkasan Minat Menu per Segmen (untuk Dashboard Admin)
CREATE TABLE IF NOT EXISTS public.ml_segment_menu_affinity (
  id BIGSERIAL PRIMARY KEY,
  run_id UUID NOT NULL REFERENCES public.ml_model_runs(run_id) ON DELETE CASCADE,
  cluster_id INTEGER,
  segment_label VARCHAR(100) NOT NULL,
  menu_id VARCHAR(50) NOT NULL REFERENCES public.menus(id) ON DELETE CASCADE,
  order_count INTEGER NOT NULL DEFAULT 0,
  total_qty INTEGER NOT NULL DEFAULT 0,
  share_pct DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_ml_affinity_run_label
  ON public.ml_segment_menu_affinity (run_id, segment_label, order_count DESC);

-- 6. Pencatatan Event Rekomendasi (impression, click, add_to_cart, purchase)
-- Menggunakan event_id unik untuk mencegah duplikasi akibat render ulang frontend.
CREATE TABLE IF NOT EXISTS public.ml_recommendation_events (
  id BIGSERIAL PRIMARY KEY,
  event_id VARCHAR(120) NOT NULL UNIQUE,
  customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL,
  menu_id VARCHAR(50) NOT NULL,
  event_type VARCHAR(30) NOT NULL CHECK (event_type IN ('impression', 'click', 'add_to_cart', 'purchase')),
  request_id VARCHAR(80) NOT NULL,
  model_version VARCHAR(80) NOT NULL DEFAULT 'popular_baseline',
  source VARCHAR(40) NOT NULL DEFAULT 'popular_baseline',
  order_number VARCHAR(50),
  order_date DATE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_ml_events_type_created
  ON public.ml_recommendation_events (event_type, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_ml_events_menu_type
  ON public.ml_recommendation_events (menu_id, event_type);
CREATE INDEX IF NOT EXISTS idx_ml_events_customer
  ON public.ml_recommendation_events (customer_id, created_at DESC)
  WHERE customer_id IS NOT NULL;

-- Publikasi atomik: menonaktifkan run aktif sebelumnya dan mengaktifkan run baru dalam 1 transaksi
CREATE OR REPLACE FUNCTION public.publish_ml_model_run(p_run_id UUID)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE
  v_run public.ml_model_runs%ROWTYPE;
BEGIN
  SELECT * INTO v_run FROM public.ml_model_runs WHERE run_id = p_run_id FOR UPDATE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'ML_RUN_NOT_FOUND';
  END IF;
  UPDATE public.ml_model_runs
    SET is_active = FALSE
    WHERE model_type = v_run.model_type AND is_active = TRUE AND run_id <> p_run_id;
  UPDATE public.ml_model_runs
    SET status = 'published', is_active = TRUE, published_at = clock_timestamp()
    WHERE run_id = p_run_id
    RETURNING * INTO v_run;
  RETURN to_jsonb(v_run);
END;
$$;

-- Keamanan RLS: seluruh akses hanya melalui service_role (backend Rust & job Python)
ALTER TABLE public.ml_model_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.ml_customer_segments ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.ml_segment_summaries ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.ml_menu_recommendations ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.ml_segment_menu_affinity ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.ml_recommendation_events ENABLE ROW LEVEL SECURITY;

REVOKE ALL ON public.ml_model_runs, public.ml_customer_segments, public.ml_segment_summaries,
  public.ml_menu_recommendations, public.ml_segment_menu_affinity, public.ml_recommendation_events
  FROM PUBLIC, anon, authenticated;

GRANT ALL ON public.ml_model_runs, public.ml_customer_segments, public.ml_segment_summaries,
  public.ml_menu_recommendations, public.ml_segment_menu_affinity, public.ml_recommendation_events
  TO service_role;

GRANT USAGE, SELECT ON SEQUENCE
  public.ml_customer_segments_id_seq,
  public.ml_segment_summaries_id_seq,
  public.ml_menu_recommendations_id_seq,
  public.ml_segment_menu_affinity_id_seq,
  public.ml_recommendation_events_id_seq
  TO service_role;

REVOKE ALL ON FUNCTION public.publish_ml_model_run(UUID) FROM PUBLIC, anon, authenticated;
GRANT EXECUTE ON FUNCTION public.publish_ml_model_run(UUID) TO service_role;

NOTIFY pgrst, 'reload schema';
COMMIT;
