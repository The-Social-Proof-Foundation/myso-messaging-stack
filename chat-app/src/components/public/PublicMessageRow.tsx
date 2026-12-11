import {useState} from 'react';
import {BadgeCheck, CornerUpLeft, Flag, MoreHorizontal, ShieldAlert, Trash2} from 'lucide-react';
import type {PublicMessage, PublicReportReason} from '@socialproof/myso-messaging-stack';

import {publicGroupsRelayer} from '../../lib/public-groups';

export interface PublicMessageActions {
  canReply: boolean;
  canReport: boolean;
  /** Staff or `MessagingDeleter`: may delete anyone's message. */
  canModerate: boolean;
  isStaff: boolean;
  onReply: (message: PublicMessage) => void;
  onDelete: (message: PublicMessage) => Promise<unknown>;
  onReport: (message: PublicMessage, reason: PublicReportReason) => Promise<unknown>;
  onMute: (member: string) => Promise<unknown>;
  onBan: (member: string) => Promise<unknown>;
}

interface Props {
  message: PublicMessage;
  parent: PublicMessage | undefined;
  self: string | undefined;
  labelFor: (address: string) => string;
  photoFor: (address: string) => string | null;
  actions: PublicMessageActions;
}

type VerifyState = 'idle' | 'checking' | 'ok' | 'failed';

const REASONS: {value: PublicReportReason; label: string}[] = [
  {value: 'spam', label: 'Spam'},
  {value: 'harassment', label: 'Harassment'},
  {value: 'scam', label: 'Scam'},
  {value: 'illegal', label: 'Illegal content'},
  {value: 'other', label: 'Something else'},
];

function time(iso: string): string {
  return new Date(iso).toLocaleTimeString([], {hour: 'numeric', minute: '2-digit'});
}

/** One public-group message with its menu (reply, verify, report, moderation). */
export function PublicMessageRow({message, parent, self, labelFor, photoFor, actions}: Readonly<Props>) {
  const [menuOpen, setMenuOpen] = useState(false);
  const [reporting, setReporting] = useState(false);
  const [verify, setVerify] = useState<VerifyState>('idle');
  const [notice, setNotice] = useState<string | null>(null);
  const mine = !!self && message.sender.toLowerCase() === self;
  const withheld = message.text === null;
  const photo = photoFor(message.sender);

  const run = async (label: string, action: () => Promise<unknown>) => {
    setMenuOpen(false);
    setReporting(false);
    try {
      await action();
      setNotice(label);
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    }
  };

  const checkSignature = async () => {
    setMenuOpen(false);
    setVerify('checking');
    // The signature (3.3 KB) is fetched only here, never with the thread.
    setVerify((await publicGroupsRelayer.verify(message).catch(() => false)) ? 'ok' : 'failed');
  };

  return (
    <div className="group/row relative flex gap-3 px-4 py-1.5 hover:bg-secondary-50 dark:hover:bg-secondary-900/60">
      {photo ? (
        <img src={photo} alt="" className="mt-0.5 h-8 w-8 shrink-0 rounded-full object-cover" />
      ) : (
        <span className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-secondary-200 text-xs font-semibold text-secondary-600 dark:bg-secondary-700 dark:text-secondary-200">
          {labelFor(message.sender).replace(/^@/, '').slice(0, 1).toUpperCase()}
        </span>
      )}
      <div className="min-w-0 flex-1">
        <div className="flex items-baseline gap-2">
          <span className="truncate text-sm font-semibold text-primary-900 dark:text-primary-50">
            {labelFor(message.sender)}
          </span>
          <span className="shrink-0 text-xs text-secondary-400">{time(message.createdAt)}</span>
          {verify === 'ok' ? (
            <span className="flex items-center gap-0.5 text-xs text-success-600" title="ML-DSA-65 signature verified">
              <BadgeCheck className="h-3.5 w-3.5" aria-hidden /> Verified
            </span>
          ) : verify === 'failed' ? (
            <span className="flex items-center gap-0.5 text-xs text-danger-500">
              <ShieldAlert className="h-3.5 w-3.5" aria-hidden /> Signature didn’t verify
            </span>
          ) : verify === 'checking' ? (
            <span className="text-xs text-secondary-400">Checking…</span>
          ) : null}
        </div>

        {parent ? (
          <div className="mt-0.5 truncate border-l-2 border-secondary-300 pl-2 text-xs text-secondary-500 dark:border-secondary-600">
            {labelFor(parent.sender)}: {parent.text ?? 'message removed'}
          </div>
        ) : null}

        {withheld ? (
          <p className="text-sm italic text-secondary-400">
            {message.deleted ? 'Message deleted' : 'Hidden while moderators review reports'}
          </p>
        ) : (
          <>
            {message.text ? (
              <p className="whitespace-pre-wrap break-words text-sm text-secondary-800 dark:text-secondary-100">
                {message.text}
              </p>
            ) : null}
            {message.attachments.map((a) =>
              a.mimeType.startsWith('image/') ? (
                <img
                  key={a.id}
                  src={publicGroupsRelayer.attachmentUrl(a.id)}
                  alt=""
                  loading="lazy"
                  className="mt-1 max-h-80 max-w-full rounded-lg border border-secondary-200 dark:border-secondary-700"
                />
              ) : (
                <video
                  key={a.id}
                  src={publicGroupsRelayer.attachmentUrl(a.id)}
                  controls
                  preload="metadata"
                  className="mt-1 max-h-80 max-w-full rounded-lg"
                />
              ),
            )}
          </>
        )}
        {notice ? <p className="mt-0.5 text-xs text-secondary-500">{notice}</p> : null}
      </div>

      {!withheld ? (
        <div className="relative">
          <button
            type="button"
            aria-label="Message actions"
            onClick={() => setMenuOpen((o) => !o)}
            className="rounded p-1 text-secondary-400 opacity-0 transition-opacity hover:bg-secondary-200 group-hover/row:opacity-100 focus:opacity-100 dark:hover:bg-secondary-700"
          >
            <MoreHorizontal className="h-4 w-4" aria-hidden />
          </button>
          {menuOpen ? (
            <div className="absolute right-0 top-7 z-20 w-48 overflow-hidden rounded-lg border border-secondary-200 bg-white py-1 text-sm shadow-lg dark:border-secondary-700 dark:bg-secondary-800">
              {actions.canReply ? (
                <MenuItem
                  icon={<CornerUpLeft className="h-4 w-4" />}
                  label="Reply"
                  onClick={() => {
                    setMenuOpen(false);
                    actions.onReply(message);
                  }}
                />
              ) : null}
              <MenuItem icon={<BadgeCheck className="h-4 w-4" />} label="Verify signature" onClick={() => void checkSignature()} />
              {actions.canReport && !mine ? (
                <MenuItem icon={<Flag className="h-4 w-4" />} label="Report…" onClick={() => setReporting(true)} />
              ) : null}
              {mine || actions.canModerate ? (
                <MenuItem
                  icon={<Trash2 className="h-4 w-4" />}
                  label="Delete"
                  danger
                  onClick={() => void run('Deleted', () => actions.onDelete(message))}
                />
              ) : null}
              {actions.isStaff && !mine ? (
                <>
                  <MenuItem label="Mute in this group" onClick={() => void run('Muted', () => actions.onMute(message.sender))} />
                  <MenuItem
                    label="Ban from this group"
                    danger
                    onClick={() => void run('Banned', () => actions.onBan(message.sender))}
                  />
                </>
              ) : null}
              {reporting ? (
                <div className="border-t border-secondary-200 pt-1 dark:border-secondary-700">
                  {REASONS.map((r) => (
                    <MenuItem
                      key={r.value}
                      label={r.label}
                      onClick={() => void run('Reported. Thanks.', () => actions.onReport(message, r.value))}
                    />
                  ))}
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function MenuItem({
  icon,
  label,
  onClick,
  danger = false,
}: Readonly<{icon?: React.ReactNode; label: string; onClick: () => void; danger?: boolean}>) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-secondary-100 dark:hover:bg-secondary-700 ${
        danger ? 'text-danger-600 dark:text-danger-400' : 'text-secondary-700 dark:text-secondary-200'
      }`}
    >
      {icon}
      {label}
    </button>
  );
}
