-- Pixel size the uploader reports for a photo or video, so chats lay out media before it loads.
ALTER TABLE public_attachments ADD COLUMN IF NOT EXISTS width INTEGER;
ALTER TABLE public_attachments ADD COLUMN IF NOT EXISTS height INTEGER;
