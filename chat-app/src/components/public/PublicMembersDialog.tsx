import {useCallback, useEffect, useMemo, useState} from 'react';
import type {PublicGroup, PublicMembership} from '@socialproof/myso-messaging-stack';

import {Button} from '../Button';
import {Dialog} from '../Dialog';
import type {usePublicGroupActions} from '../../hooks/usePublicGroups';
import {useWalletAvatarMap} from '../../hooks/useWalletAvatarMap';
import {publicGroupsRelayer} from '../../lib/public-groups';

const PAGE = 100;

interface Props {
  open: boolean;
  onClose: () => void;
  group: PublicGroup;
  /** The viewer's own standing (undefined when signed out or not a member). */
  me: PublicMembership | undefined;
  self: string | undefined;
  actions: ReturnType<typeof usePublicGroupActions>;
}

function same(a: string, b: string | undefined) {
  return !!b && a.toLowerCase() === b.toLowerCase();
}

/**
 * Staff first, then members a page at a time. Admins can appoint and remove moderators;
 * staff can mute and ban members (never other staff: the contract refuses it).
 */
export function PublicMembersDialog({open, onClose, group, me, self, actions}: Readonly<Props>) {
  const [members, setMembers] = useState<string[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadPage = useCallback(async (after: string | null) => {
    setLoading(true);
    try {
      const page = await publicGroupsRelayer.getMembers(group.groupId, {cursor: after ?? undefined, limit: PAGE});
      setMembers((current) => (after ? [...current, ...page.members] : page.members));
      setCursor(page.nextCursor);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [group.groupId]);

  useEffect(() => {
    if (open) void loadPage(null);
  }, [open, loadPage]);

  const isStaff = (a: string) => group.staff.some((s) => same(s, a));
  const isModerator = (a: string) => group.moderators.some((m) => same(m, a));
  const staffFirst = useMemo(() => {
    const rest = members.filter((m) => !group.staff.some((s) => same(s, m)));
    return [...group.staff, ...rest];
  }, [members, group.staff]);
  const {labelFor, photoFor} = useWalletAvatarMap(staffFirst);

  const act = async (key: string, action: () => Promise<unknown>) => {
    setBusy(key);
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
    <Dialog
      open={open}
      title={`Members · ${group.memberCount.toLocaleString()}`}
      onClose={onClose}
      busy={!!busy}
      maxWidthClass="max-w-lg"
      footer={
        <Button variant="ghost" onClick={onClose} disabled={!!busy}>
          Close
        </Button>
      }
    >
      <ul className="-mx-2 max-h-[60vh] divide-y divide-secondary-100 overflow-y-auto dark:divide-secondary-800">
        {staffFirst.map((address) => {
          const staff = isStaff(address);
          const moderator = isModerator(address);
          const mine = same(address, self);
          const photo = photoFor(address);
          return (
            <li key={address} className="flex items-center gap-3 px-2 py-2">
              {photo ? (
                <img src={photo} alt="" className="h-8 w-8 shrink-0 rounded-full object-cover" />
              ) : (
                <span className="h-8 w-8 shrink-0 rounded-full bg-secondary-200 dark:bg-secondary-700" />
              )}
              <span className="min-w-0 flex-1 truncate text-sm text-secondary-800 dark:text-secondary-100">
                {labelFor(address)}
                {mine ? <span className="text-secondary-400"> (you)</span> : null}
              </span>
              {staff ? (
                <span className="rounded bg-primary-500/10 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-primary-600 dark:text-primary-300">
                  {moderator ? 'Moderator' : same(address, group.creator) ? 'Owner' : 'Admin'}
                </span>
              ) : null}
              {!mine && me?.admin && (moderator || !staff) ? (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={!!busy}
                  onClick={() => void act(`mod:${address}`, () => actions.setModerator(address, !moderator))}
                >
                  {busy === `mod:${address}` ? '…' : moderator ? 'Remove moderator' : 'Make moderator'}
                </Button>
              ) : null}
              {!mine && me?.staff && !staff ? (
                <>
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={!!busy}
                    onClick={() => void act(`mute:${address}`, () => actions.setMuted(address, true))}
                  >
                    Mute
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={!!busy}
                    onClick={() => void act(`ban:${address}`, () => actions.ban(address))}
                  >
                    Ban
                  </Button>
                </>
              ) : null}
            </li>
          );
        })}
      </ul>
      {cursor ? (
        <div className="flex justify-center pt-3">
          <Button variant="secondary" size="sm" disabled={loading} onClick={() => void loadPage(cursor)}>
            {loading ? 'Loading…' : 'Show more'}
          </Button>
        </div>
      ) : null}
      {busy ? <p className="pt-2 text-xs text-secondary-500">Waiting for the chain…</p> : null}
      {error ? <p className="pt-2 text-xs text-danger-500">{error}</p> : null}
    </Dialog>
  );
}
