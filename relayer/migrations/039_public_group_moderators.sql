-- Moderators apart from admins: `staff` keeps everyone with moderation powers.
ALTER TABLE public_groups ADD COLUMN IF NOT EXISTS moderators JSONB NOT NULL DEFAULT '[]'::jsonb;
