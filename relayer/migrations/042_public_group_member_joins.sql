-- When each member joined a public group (chain time of the join event), for the members list.
CREATE TABLE IF NOT EXISTS public_group_member_joins (
    group_id TEXT NOT NULL,
    member TEXT NOT NULL,
    joined_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (group_id, member)
);

-- Creators joined when they made the group; later joiners are filled from new join events.
INSERT INTO public_group_member_joins (group_id, member, joined_at)
SELECT lower(group_id), lower(creator), created_at FROM public_groups
ON CONFLICT (group_id, member) DO NOTHING;
