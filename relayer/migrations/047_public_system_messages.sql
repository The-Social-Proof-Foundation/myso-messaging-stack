-- Member joined / left / removed lines in public group history: relayer-written, unsigned.
ALTER TABLE public_messages ALTER COLUMN key_id DROP NOT NULL;
