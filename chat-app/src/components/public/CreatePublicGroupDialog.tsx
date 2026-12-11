import {useState} from 'react';
import {PUBLIC_GROUP_DATA_KEYS} from '@socialproof/myso-messaging-stack';

import {Button} from '../Button';
import {Dialog} from '../Dialog';
import {useOptionalMessaging} from '../../contexts/MessagingClientContext';
import {publicGroupsRelayer, validateHandle} from '../../lib/public-groups';
import {signAndExecuteTransactionAndWait} from '../../lib/sign-and-wait';

/** `metadata` limits, in bytes: names 128, data values 256. */
const NAME_MAX_BYTES = 128;
const RULES_MAX_BYTES = 256;
const byteLength = (s: string) => new TextEncoder().encode(s).length;

interface Props {
  open: boolean;
  onClose: () => void;
  /** Called with the new group's path once the relayer has indexed it. */
  onCreated: (path: string) => void;
}

const inputClass =
  'w-full rounded-lg border border-secondary-300 bg-white px-3 py-2 text-sm text-secondary-900 outline-none focus:border-primary-500 dark:border-secondary-600 dark:bg-secondary-800 dark:text-secondary-100';

/** Creates a public group (name, @handle, rules) in one transaction. */
export function CreatePublicGroupDialog({open, onClose, onCreated}: Readonly<Props>) {
  const {client, signer} = useOptionalMessaging();
  const [name, setName] = useState('');
  const [handle, setHandle] = useState('');
  const [rules, setRules] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const cleanHandle = handle.trim().replace(/^@/, '').toLowerCase();
  const handleError = cleanHandle ? validateHandle(cleanHandle) : null;
  const nameTooLong = byteLength(name.trim()) > NAME_MAX_BYTES;
  const rulesTooLong = byteLength(rules.trim()) > RULES_MAX_BYTES;
  const canSubmit =
    !!client && !!signer && name.trim().length > 0 && !nameTooLong && !rulesTooLong && !handleError && !busy;

  const submit = async () => {
    if (!client || !signer) return;
    setBusy(true);
    setError(null);
    try {
      if (cleanHandle) {
        const taken = await publicGroupsRelayer.getGroupByHandle(cleanHandle).then(
          () => true,
          () => false,
        );
        if (taken) throw new Error(`@${cleanHandle} is taken`);
      }
      const {transaction, groupId} = client.messaging.publicGroups.tx.create({
        sender: signer.toMySoAddress(),
        name: name.trim(),
        handle: cleanHandle || undefined,
        groupData: rules.trim() ? {[PUBLIC_GROUP_DATA_KEYS.rules]: rules.trim()} : undefined,
      });
      await signAndExecuteTransactionAndWait(client, signer, transaction);
      // The relayer learns of the group from the chain; wait so the page opens populated.
      for (let i = 0; i < 30; i++) {
        const found = await publicGroupsRelayer.getGroup(groupId).then(
          () => true,
          () => false,
        );
        if (found) break;
        await new Promise((r) => setTimeout(r, 1_000));
      }
      setName('');
      setHandle('');
      setRules('');
      onCreated(`/g/${cleanHandle || groupId}`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      title="New public group"
      onClose={onClose}
      busy={busy}
      footer={
        <>
          <Button variant="ghost" onClick={onClose} disabled={busy}>
            Cancel
          </Button>
          <Button onClick={() => void submit()} disabled={!canSubmit}>
            {busy ? 'Creating…' : 'Create'}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <p className="text-sm text-secondary-500 dark:text-secondary-400">
          Anyone can read and join a public group. Messages aren’t encrypted.
        </p>
        <label className="block space-y-1">
          <span className="text-xs font-medium text-secondary-600 dark:text-secondary-300">Name</span>
          <input
            className={inputClass}
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="Rust builders"
          />
          {nameTooLong ? <span className="text-xs text-danger-500">Name is too long</span> : null}
        </label>
        <label className="block space-y-1">
          <span className="text-xs font-medium text-secondary-600 dark:text-secondary-300">Handle (optional)</span>
          <input
            className={inputClass}
            value={handle}
            onChange={(e) => setHandle(e.target.value)}
            placeholder="@rustbuilders"
          />
          {handleError ? <span className="text-xs text-danger-500">{handleError}</span> : null}
        </label>
        <label className="block space-y-1">
          <span className="text-xs font-medium text-secondary-600 dark:text-secondary-300">Rules (optional)</span>
          <textarea
            className={`${inputClass} min-h-20`}
            value={rules}
            onChange={(e) => setRules(e.target.value)}
            placeholder="Be kind. No spam."
          />
          <span className={`text-xs ${rulesTooLong ? 'text-danger-500' : 'text-secondary-400'}`}>
            {byteLength(rules.trim())}/{RULES_MAX_BYTES}
          </span>
        </label>
        {error ? <p className="text-sm text-danger-500">{error}</p> : null}
      </div>
    </Dialog>
  );
}
