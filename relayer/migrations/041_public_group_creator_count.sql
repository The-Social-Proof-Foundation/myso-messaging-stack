-- Creating a public group makes the creator its first member, but the create event carries no
-- count, so groups nobody else had joined were stored with zero members.
UPDATE public_groups SET member_count = 1 WHERE member_count = 0;
