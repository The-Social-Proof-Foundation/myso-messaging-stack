ALTER TABLE messages
    DROP CONSTRAINT IF EXISTS messages_system_type_check;
ALTER TABLE messages
    ADD CONSTRAINT messages_system_type_check CHECK (
        system_type IS NULL
        OR system_type IN (
            'member_joined', 'member_left', 'member_removed', 'escrow_paid', 'escrow_claimed'
        )
    );
