import {useQueryClient} from '@tanstack/react-query';
import {useEffect, useState} from 'react';
import {
  PUBLIC_GROUP_DATA_KEYS,
  PUBLIC_JOIN_MODE_CLOSED,
  PUBLIC_JOIN_MODE_OPEN,
  PUBLIC_POSTING_ADMINS_ONLY,
  PUBLIC_POSTING_ALL_MEMBERS,
  type NotificationMode,
  type PublicGroup,
} from '@socialproof/myso-messaging-stack';

import {Button} from '../Button';
import {Dialog} from '../Dialog';
import {IosToggle} from '../IosToggle';
import {useOptionalMessaging} from '../../contexts/MessagingClientContext';
import {publicPrefsKey, type usePublicGroupActions} from '../../hooks/usePublicGroups';

const SLOW_MODES: {secs: number; label: string}[] = [
  {secs: 0, label: 'Off'},
  {secs: 10, label: '10 seconds'},
  {secs: 30, label: '30 seconds'},
  {secs: 60, label: '1 minute'},
  {secs: 300, label: '5 minutes'},
  {secs: 3600, label: '1 hour'},
];

const NOTIFICATION_MODES: {value: NotificationMode; label: string}[] = [
  {value: 'all', label: 'Every message'},
  {value: 'mentions', label: 'Mentions and replies'},
  {value: 'none', label: 'Off'},
];

interface Props {
  open: boolean;
  onClose: () => void;
  group: PublicGroup;
  isMember: boolean;
  isStaff: boolean;
  actions: ReturnType<typeof usePublicGroupActions>;
}

const selectClass =
  'rounded-lg border border-secondary-300 bg-white px-2 py-1.5 text-sm text-secondary-900 dark:border-secondary-600 dark:bg-secondary-800 dark:text-secondary-100';

/** Notifications for members; slow mode, posting, joining, cap and rules for staff. */
export function PublicGroupSettingsDialog({open, onClose, group, isMember, isStaff, actions}: Readonly<Props>) {
  const {client, signer} = useOptionalMessaging();
  const queryClient = useQueryClient();
  const [notificationMode, setNotificationMode] = useState<NotificationMode>('all');
  const [rules, setRules] = useState(group.rules ?? '');
  const [cap, setCap] = useState(String(group.memberCap || ''));
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !isMember || !client || !signer) return;
    // Public groups have no encryption history, so this goes to the transport by group id.
    client.messaging.transport
      .getConversationPrefs({signer, groupId: group.groupId})
      .then((p) => setNotificationMode(p.notificationMode))
      .catch(() => undefined);
  }, [open, isMember, client, signer, group.groupId]);

  useEffect(() => {
    setRules(group.rules ?? '');
    setCap(String(group.memberCap || ''));
  }, [group.rules, group.memberCap]);

  const apply = async (label: string, action: () => Promise<unknown>) => {
    setBusy(label);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <Dialog open={open} title="Group settings" onClose={onClose} busy={!!busy}
      footer={<Button variant="ghost" onClick={onClose} disabled={!!busy}>Done</Button>}>
      <div className="space-y-5 text-sm">
        {isMember && client && signer ? (
          <Row label="Notifications">
            <select
              className={selectClass}
              value={notificationMode}
              disabled={!!busy}
              onChange={(e) => {
                const mode = e.target.value as NotificationMode;
                setNotificationMode(mode);
                void apply('notifications', async () => {
                  await client.messaging.transport.putConversationPrefs({signer, groupId: group.groupId, notificationMode: mode});
                  await queryClient.invalidateQueries({queryKey: publicPrefsKey(group.groupId)});
                });
              }}
            >
              {NOTIFICATION_MODES.map((m) => (
                <option key={m.value} value={m.value}>
                  {m.label}
                </option>
              ))}
            </select>
          </Row>
        ) : null}

        {isStaff ? (
          <>
            <Row label="Slow mode" hint="How often each member can post. Staff aren’t limited.">
              <select
                className={selectClass}
                value={group.slowModeSecs}
                disabled={!!busy}
                onChange={(e) => void apply('slow mode', () => actions.setSlowMode(Number(e.target.value)))}
              >
                {SLOW_MODES.some((m) => m.secs === group.slowModeSecs) ? null : (
                  <option value={group.slowModeSecs}>{group.slowModeSecs}s</option>
                )}
                {SLOW_MODES.map((m) => (
                  <option key={m.secs} value={m.secs}>
                    {m.label}
                  </option>
                ))}
              </select>
            </Row>
            <Row label="Announcements only" hint="Only admins and moderators can post.">
              <IosToggle
                checked={group.announcementsOnly}
                disabled={!!busy}
                onChange={(on: boolean) =>
                  void apply('posting', () =>
                    actions.setPostingMode(on ? PUBLIC_POSTING_ADMINS_ONLY : PUBLIC_POSTING_ALL_MEMBERS),
                  )
                }
              />
            </Row>
            <Row label="Open to new members" hint="Turn off to pause joins, e.g. during a raid.">
              <IosToggle
                checked={group.joinOpen}
                disabled={!!busy}
                onChange={(on: boolean) =>
                  void apply('joining', () => actions.setJoinMode(on ? PUBLIC_JOIN_MODE_OPEN : PUBLIC_JOIN_MODE_CLOSED))
                }
              />
            </Row>
            <Row label="Member limit" hint="Empty for no limit.">
              <span className="flex gap-2">
                <input
                  className={`${selectClass} w-24`}
                  inputMode="numeric"
                  value={cap}
                  onChange={(e) => setCap(e.target.value.replace(/\D/g, ''))}
                />
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={!!busy || Number(cap || 0) === group.memberCap}
                  onClick={() => void apply('member limit', () => actions.setMemberCap(Number(cap || 0)))}
                >
                  Save
                </Button>
              </span>
            </Row>
            <div className="space-y-1">
              <span className="font-medium text-secondary-700 dark:text-secondary-200">Rules</span>
              <textarea
                className={`${selectClass} min-h-20 w-full`}
                value={rules}
                onChange={(e) => setRules(e.target.value)}
              />
              <div className="flex justify-end">
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={!!busy || rules.trim() === (group.rules ?? '') || new TextEncoder().encode(rules.trim()).length > 256}
                  onClick={() => void apply('rules', () => actions.setGroupData(PUBLIC_GROUP_DATA_KEYS.rules, rules.trim()))}
                >
                  Save rules
                </Button>
              </div>
            </div>
          </>
        ) : null}

        {busy ? <p className="text-xs text-secondary-500">Saving {busy}… chain changes take a few seconds to show.</p> : null}
        {error ? <p className="text-xs text-danger-500">{error}</p> : null}
      </div>
    </Dialog>
  );
}

function Row({label, hint, children}: Readonly<{label: string; hint?: string; children: React.ReactNode}>) {
  return (
    <div className="flex items-center justify-between gap-4">
      <div>
        <div className="font-medium text-secondary-700 dark:text-secondary-200">{label}</div>
        {hint ? <div className="text-xs text-secondary-500 dark:text-secondary-400">{hint}</div> : null}
      </div>
      {children}
    </div>
  );
}
