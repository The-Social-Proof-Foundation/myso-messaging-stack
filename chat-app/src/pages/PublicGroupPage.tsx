import {useEffect, useMemo, useRef, useState} from 'react';
import {Link, useParams} from 'react-router-dom';
import {ArrowLeft, Link2, Lock, Paperclip, Settings, Users, X} from 'lucide-react';
import {
  PqSignatureRequiredError,
  PUBLIC_MAX_ATTACHMENTS,
  PUBLIC_MAX_TEXT_CHARS,
  PublicGroupsError,
  type PublicMessage,
} from '@socialproof/myso-messaging-stack';

import {Button} from '../components/Button';
import {PublicGroupSettingsDialog} from '../components/public/PublicGroupSettingsDialog';
import {PublicMembersDialog} from '../components/public/PublicMembersDialog';
import {PublicMessageRow} from '../components/public/PublicMessageRow';
import {useMySocialAuth} from '../contexts/MySocialAuthContext';
import {
  usePublicGroup,
  usePublicGroupActions,
  usePublicMembership,
  usePublicOnlineCount,
  usePublicThread,
} from '../hooks/usePublicGroups';
import {useWalletAvatarMap} from '../hooks/useWalletAvatarMap';
import {formatRetry, publicGroupShareUrl, resolveMentions, setPublicReadOrder} from '../lib/public-groups';

const ATTACHMENT_TYPES = 'image/jpeg,image/png,image/gif,image/webp,video/mp4,video/quicktime';

/** `/g/:ref` (handle or group id): read-only for visitors, full thread for members. */
export function PublicGroupPage() {
  const {ref} = useParams<{ref: string}>();
  const groupQuery = usePublicGroup(ref);
  const group = groupQuery.data;
  const groupId = group?.groupId;
  const actions = usePublicGroupActions(groupId);
  const membership = usePublicMembership(groupId, actions.address);
  const online = usePublicOnlineCount(groupId);
  const thread = usePublicThread(groupId);
  const {login, auth} = useMySocialAuth();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [membersOpen, setMembersOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [joinError, setJoinError] = useState<string | null>(null);
  const [joining, setJoining] = useState(false);

  const senders = useMemo(() => [...new Set(thread.messages.map((m) => m.sender))], [thread.messages]);
  const {labelFor, photoFor} = useWalletAvatarMap(senders);
  const byId = useMemo(() => new Map(thread.messages.map((m) => [m.id, m])), [thread.messages]);
  const [replyTo, setReplyTo] = useState<PublicMessage | null>(null);

  const scroller = useRef<HTMLDivElement>(null);
  const pinnedToBottom = useRef(true);
  useEffect(() => {
    const el = scroller.current;
    if (el && pinnedToBottom.current) el.scrollTop = el.scrollHeight;
  }, [thread.messages.length]);

  // Everything loaded is on screen once the thread is open: advance this device's read position.
  const newestOrder = thread.messages.at(-1)?.order ?? 0;
  useEffect(() => {
    if (groupId && newestOrder > 0) setPublicReadOrder(groupId, newestOrder);
  }, [groupId, newestOrder]);

  if (groupQuery.isLoading) {
    return <main className="flex flex-1 items-center justify-center text-sm text-secondary-500">Loading…</main>;
  }
  const notFound = !groupQuery.error || (groupQuery.error instanceof PublicGroupsError && groupQuery.error.status === 404);
  if (!group && !notFound) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-3 text-sm text-secondary-500">
        <p className="text-danger-500">
          Couldn’t load this group. {groupQuery.error instanceof Error ? groupQuery.error.message : ''}
        </p>
        <Button variant="secondary" size="sm" onClick={() => void groupQuery.refetch()}>
          Try again
        </Button>
      </main>
    );
  }
  if (!group) {
    return (
      <main className="flex flex-1 flex-col items-center justify-center gap-3 text-sm text-secondary-500">
        <p>That group doesn’t exist.</p>
        <Link to="/explore" className="text-primary-600 hover:underline">
          Browse public groups
        </Link>
      </main>
    );
  }

  const me = membership.data;
  const isMember = !!me?.member;
  const isStaff = !!me?.staff;

  const copyLink = async () => {
    await navigator.clipboard.writeText(publicGroupShareUrl(group));
    setCopied(true);
    setTimeout(() => setCopied(false), 1_500);
  };

  const join = async () => {
    setJoining(true);
    setJoinError(null);
    try {
      await actions.join();
    } catch (e) {
      setJoinError(e instanceof Error ? e.message : String(e));
    } finally {
      setJoining(false);
    }
  };

  return (
    <main className="flex min-h-0 flex-1 flex-col">
      <header className="flex items-center gap-3 border-b border-secondary-200 bg-white px-4 py-3 dark:border-secondary-700 dark:bg-secondary-900">
        <Link to="/explore" aria-label="Back to public groups" className="text-secondary-500 hover:text-secondary-800 dark:hover:text-secondary-200">
          <ArrowLeft className="h-5 w-5" aria-hidden />
        </Link>
        {group.avatarUrl ? <img src={group.avatarUrl} alt="" className="h-9 w-9 rounded-full object-cover" /> : null}
        <div className="min-w-0 flex-1">
          <h1 className="truncate text-base font-semibold text-primary-900 dark:text-primary-50">{group.name}</h1>
          <p className="truncate text-xs text-secondary-500 dark:text-secondary-400">
            {group.handle ? `@${group.handle} · ` : ''}
            {group.memberCount.toLocaleString()} members
            {online.data !== undefined ? ` · ${online.data.toLocaleString()} online` : ''}
          </p>
        </div>
        <Button variant="ghost" size="sm" onClick={() => setMembersOpen(true)} aria-label="Members">
          <Users className="h-4 w-4" aria-hidden />
        </Button>
        <Button variant="ghost" size="sm" onClick={() => void copyLink()} aria-label="Copy link">
          <Link2 className="mr-1 h-4 w-4" aria-hidden /> {copied ? 'Copied' : 'Share'}
        </Button>
        {isMember ? (
          <Button variant="ghost" size="sm" onClick={() => setSettingsOpen(true)} aria-label="Group settings">
            <Settings className="h-4 w-4" aria-hidden />
          </Button>
        ) : null}
      </header>

      {group.rules ? (
        <div className="border-b border-secondary-200 bg-secondary-50 px-4 py-2 text-xs text-secondary-600 dark:border-secondary-700 dark:bg-secondary-900/60 dark:text-secondary-300">
          <span className="font-semibold">Rules: </span>
          {group.rules}
        </div>
      ) : null}

      <div
        ref={scroller}
        className="min-h-0 flex-1 overflow-y-auto py-2"
        onScroll={(e) => {
          const el = e.currentTarget;
          pinnedToBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
        }}
      >
        {thread.hasOlder ? (
          <div className="flex justify-center py-2">
            <Button variant="secondary" size="sm" onClick={() => void thread.loadOlder()}>
              Load earlier messages
            </Button>
          </div>
        ) : null}
        {thread.error ? <p className="px-4 text-sm text-danger-500">{thread.error}</p> : null}
        {!thread.loading && thread.messages.length === 0 ? (
          <p className="px-4 py-16 text-center text-sm text-secondary-500">No messages yet.</p>
        ) : null}
        {thread.messages.map((m) => (
          <PublicMessageRow
            key={m.id}
            message={m}
            parent={m.replyTo ? byId.get(m.replyTo) : undefined}
            self={actions.address}
            labelFor={labelFor}
            photoFor={photoFor}
            actions={{
              canReply: !!me?.canPost,
              canReport: isMember,
              canModerate: !!me?.canDelete,
              isStaff,
              onReply: setReplyTo,
              onDelete: async (msg) => thread.merge([await actions.remove(msg.id)]),
              onReport: (msg, reason) => actions.report(reason, msg.id),
              onMute: (member) => actions.setMuted(member, true),
              onBan: (member) => actions.ban(member),
            }}
          />
        ))}
      </div>

      <footer className="border-t border-secondary-200 bg-white px-4 py-3 dark:border-secondary-700 dark:bg-secondary-900">
        {!actions.signedIn ? (
          <div className="flex items-center justify-between gap-3 text-sm text-secondary-600 dark:text-secondary-300">
            <span>Sign in to join and post.</span>
            {auth ? <Button onClick={login}>Sign in</Button> : null}
          </div>
        ) : membership.isLoading ? null : !isMember ? (
          <div className="flex items-center justify-between gap-3 text-sm">
            <span className="text-secondary-600 dark:text-secondary-300">
              {group.joinOpen ? 'You’re reading as a visitor.' : 'This group isn’t taking new members right now.'}
            </span>
            <span className="flex flex-col items-end gap-1">
              <Button onClick={() => void join()} disabled={joining || !group.joinOpen}>
                {joining ? 'Joining…' : 'Join'}
              </Button>
              {joinError ? <span className="text-xs text-danger-500">{joinError}</span> : null}
            </span>
          </div>
        ) : me?.muted ? (
          <p className="text-sm text-secondary-500">You’re muted in this group.</p>
        ) : group.announcementsOnly && !isStaff ? (
          <p className="flex items-center gap-2 text-sm text-secondary-500">
            <Lock className="h-4 w-4" aria-hidden /> Only admins and moderators can post here.
          </p>
        ) : !actions.canSignMessages ? (
          <p className="text-sm text-secondary-500">
            Posting needs your account’s recovery phrase key (post-quantum signing). Restore it in Settings to post.
          </p>
        ) : (
          <Composer
            slowModeSecs={isStaff ? 0 : group.slowModeSecs}
            replyTo={replyTo}
            replyLabel={replyTo ? labelFor(replyTo.sender) : ''}
            onCancelReply={() => setReplyTo(null)}
            onSend={async (input) => {
              const sent = await actions.send({...input, replyTo: replyTo?.id});
              thread.merge([sent]);
              setReplyTo(null);
              pinnedToBottom.current = true;
            }}
          />
        )}
      </footer>

      <PublicMembersDialog
        open={membersOpen}
        onClose={() => setMembersOpen(false)}
        group={group}
        me={me}
        self={actions.address}
        actions={actions}
      />

      <PublicGroupSettingsDialog
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        group={group}
        isMember={isMember}
        isStaff={!!me?.admin}
        actions={actions}
      />
    </main>
  );
}

function Composer({
  slowModeSecs,
  replyTo,
  replyLabel,
  onCancelReply,
  onSend,
}: Readonly<{
  slowModeSecs: number;
  replyTo: PublicMessage | null;
  replyLabel: string;
  onCancelReply: () => void;
  onSend: (input: {text: string; mentions: string[]; files: File[]}) => Promise<void>;
}>) {
  const [text, setText] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [waitUntil, setWaitUntil] = useState(0);
  const [, tick] = useState(0);

  const waitSecs = Math.max(0, Math.ceil((waitUntil - Date.now()) / 1000));
  useEffect(() => {
    if (waitSecs <= 0) return;
    const t = setInterval(() => tick((n) => n + 1), 1_000);
    return () => clearInterval(t);
  }, [waitSecs]);

  const tooLong = text.length > PUBLIC_MAX_TEXT_CHARS;
  const canSend = !sending && waitSecs === 0 && !tooLong && (text.trim().length > 0 || files.length > 0);

  const send = async () => {
    setSending(true);
    setError(null);
    try {
      const mentions = await resolveMentions(text);
      await onSend({text: text.trim(), mentions, files});
      setText('');
      setFiles([]);
      if (slowModeSecs > 0) setWaitUntil(Date.now() + slowModeSecs * 1000);
    } catch (e) {
      if (e instanceof PublicGroupsError && e.status === 429) {
        setWaitUntil(Date.now() + (e.retryAfterSecs ?? 10) * 1000);
        setError(
          e.code === 'SLOW_MODE'
            ? 'Slow mode is on.'
            : e.code === 'NEW_ACCOUNT_SLOW'
              ? 'New accounts can post once every 30 seconds.'
              : e.code === 'SPAM_MUTED'
                ? 'Too many repeated messages; you’re paused here for a bit.'
                : 'You’re sending too fast.',
        );
      } else if (e instanceof PqSignatureRequiredError) {
        setError('Posting needs your recovery phrase key. Restore it in Settings.');
      } else if (e instanceof PublicGroupsError && e.code === 'LINKS_NOT_ALLOWED_YET') {
        setError(e.message);
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="space-y-2">
      {replyTo ? (
        <div className="flex items-center justify-between rounded-md bg-secondary-100 px-3 py-1 text-xs text-secondary-600 dark:bg-secondary-800 dark:text-secondary-300">
          <span className="truncate">Replying to {replyLabel}</span>
          <button type="button" onClick={onCancelReply} aria-label="Cancel reply">
            <X className="h-3.5 w-3.5" aria-hidden />
          </button>
        </div>
      ) : null}
      {files.length > 0 ? (
        <div className="flex flex-wrap gap-2 text-xs">
          {files.map((f, i) => (
            <span key={`${f.name}-${i}`} className="flex items-center gap-1 rounded bg-secondary-100 px-2 py-0.5 dark:bg-secondary-800">
              {f.name}
              <button type="button" aria-label={`Remove ${f.name}`} onClick={() => setFiles(files.filter((_, j) => j !== i))}>
                <X className="h-3 w-3" aria-hidden />
              </button>
            </span>
          ))}
        </div>
      ) : null}
      <div className="flex items-end gap-2">
        <label className="cursor-pointer rounded-lg p-2 text-secondary-500 hover:bg-secondary-100 dark:hover:bg-secondary-800" aria-label="Attach">
          <Paperclip className="h-5 w-5" aria-hidden />
          <input
            type="file"
            className="hidden"
            accept={ATTACHMENT_TYPES}
            multiple
            onChange={(e) => {
              const picked = [...(e.target.files ?? [])];
              setFiles((current) => [...current, ...picked].slice(0, PUBLIC_MAX_ATTACHMENTS));
              e.target.value = '';
            }}
          />
        </label>
        <textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              if (canSend) void send();
            }
          }}
          rows={1}
          placeholder="Message — @username to mention"
          className="max-h-40 min-h-10 flex-1 resize-none rounded-lg border border-secondary-300 bg-white px-3 py-2 text-sm text-secondary-900 outline-none focus:border-primary-500 dark:border-secondary-600 dark:bg-secondary-800 dark:text-secondary-100"
        />
        <Button onClick={() => void send()} disabled={!canSend}>
          {sending ? 'Sending…' : waitSecs > 0 ? formatRetry(waitSecs) : 'Send'}
        </Button>
      </div>
      {tooLong ? (
        <p className="text-xs text-danger-500">
          {text.length.toLocaleString()}/{PUBLIC_MAX_TEXT_CHARS.toLocaleString()} characters
        </p>
      ) : null}
      {error ? <p className="text-xs text-danger-500">{error}</p> : null}
    </div>
  );
}
