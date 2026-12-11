import {useState} from 'react';
import {Link, useNavigate} from 'react-router-dom';
import {Plus, Search, Users} from 'lucide-react';
import type {PublicDiscoverySort, PublicGroup} from '@socialproof/myso-messaging-stack';

import {Button} from '../components/Button';
import {CreatePublicGroupDialog} from '../components/public/CreatePublicGroupDialog';
import {useOptionalMessaging} from '../contexts/MessagingClientContext';
import {useJoinedPublicGroups, usePublicGroupDiscovery} from '../hooks/usePublicGroups';
import {publicGroupPath} from '../lib/public-groups';

const SORTS: {value: PublicDiscoverySort; label: string}[] = [
  {value: 'trending', label: 'Active'},
  {value: 'members', label: 'Largest'},
  {value: 'new', label: 'New'},
];

function relativeTime(iso: string | null): string {
  if (!iso) return 'No messages yet';
  const minutes = Math.round((Date.now() - new Date(iso).getTime()) / 60_000);
  if (minutes < 1) return 'Active now';
  if (minutes < 60) return `Active ${minutes}m ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `Active ${hours}h ago`;
  return `Active ${Math.round(hours / 24)}d ago`;
}

function GroupCard({group}: Readonly<{group: PublicGroup}>) {
  return (
    <Link
      to={publicGroupPath(group)}
      className="flex items-center gap-3 rounded-xl border border-secondary-200 bg-white px-4 py-3 transition-colors hover:bg-secondary-50 dark:border-secondary-700 dark:bg-secondary-900 dark:hover:bg-secondary-800"
    >
      {group.avatarUrl ? (
        <img src={group.avatarUrl} alt="" className="h-11 w-11 shrink-0 rounded-full object-cover" />
      ) : (
        <span className="flex h-11 w-11 shrink-0 items-center justify-center rounded-full bg-primary-100 text-base font-semibold text-primary-700 dark:bg-primary-900 dark:text-primary-200">
          {group.name.slice(0, 1).toUpperCase()}
        </span>
      )}
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-semibold text-primary-900 dark:text-primary-50">
          {group.name}
        </span>
        <span className="block truncate text-xs text-secondary-500 dark:text-secondary-400">
          {group.handle ? `@${group.handle} · ` : ''}
          {group.memberCount.toLocaleString()} members · {relativeTime(group.lastMessageAt)}
        </span>
      </span>
    </Link>
  );
}

/** `/explore`: search and browse public groups. Works signed out. */
export function ExplorePublicGroupsPage() {
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<PublicDiscoverySort>('trending');
  const [creating, setCreating] = useState(false);
  const {signer} = useOptionalMessaging();
  const navigate = useNavigate();
  const discovery = usePublicGroupDiscovery(query, sort);
  const groups = discovery.data?.pages.flatMap((p) => p.groups) ?? [];
  const joined = useJoinedPublicGroups().data ?? [];

  return (
    <main className="flex-1 overflow-y-auto px-4 py-8 sm:px-6">
      <div className="mx-auto max-w-2xl space-y-5">
        <div className="flex items-start justify-between gap-3">
          <div>
            <h1 className="text-2xl font-semibold text-primary-900 dark:text-primary-50">Public groups</h1>
            <p className="mt-1 text-sm text-secondary-500 dark:text-secondary-400">
              Open groups anyone can read. Join to post.
            </p>
          </div>
          {signer ? (
            <Button onClick={() => setCreating(true)}>
              <Plus className="mr-1.5 h-4 w-4" aria-hidden /> Create
            </Button>
          ) : null}
        </div>

        {joined.length > 0 && !query ? (
          <section className="space-y-2">
            <h2 className="text-xs font-semibold uppercase tracking-wide text-secondary-500">Your groups</h2>
            {joined.map((g) => (
              <GroupCard key={g.groupId} group={g} />
            ))}
          </section>
        ) : null}

        <div className="flex flex-col gap-3 sm:flex-row sm:items-center">
          <label className="relative flex-1">
            <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-secondary-400" aria-hidden />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Search by name or @handle"
              className="w-full rounded-lg border border-secondary-300 bg-white py-2 pl-9 pr-3 text-sm text-secondary-900 outline-none focus:border-primary-500 dark:border-secondary-600 dark:bg-secondary-800 dark:text-secondary-100"
            />
          </label>
          <div className="flex gap-1 rounded-lg bg-secondary-100 p-1 dark:bg-secondary-800" role="tablist">
            {SORTS.map((s) => (
              <button
                key={s.value}
                type="button"
                role="tab"
                aria-selected={sort === s.value}
                onClick={() => setSort(s.value)}
                className={`rounded-md px-3 py-1 text-xs font-medium transition-colors ${
                  sort === s.value
                    ? 'bg-white text-primary-900 shadow-sm dark:bg-secondary-700 dark:text-primary-50'
                    : 'text-secondary-600 hover:text-secondary-900 dark:text-secondary-300'
                }`}
              >
                {s.label}
              </button>
            ))}
          </div>
        </div>

        {discovery.isError ? (
          <p className="text-sm text-danger-500">Couldn’t load groups. {(discovery.error as Error).message}</p>
        ) : discovery.isLoading ? (
          <p className="text-sm text-secondary-500">Loading…</p>
        ) : groups.length === 0 ? (
          <div className="flex flex-col items-center gap-2 py-16 text-center text-sm text-secondary-500">
            <Users className="h-8 w-8 opacity-60" aria-hidden />
            {query ? 'No groups match that search.' : 'No public groups yet.'}
          </div>
        ) : (
          <div className="space-y-2">
            {groups.map((g) => (
              <GroupCard key={g.groupId} group={g} />
            ))}
            {discovery.hasNextPage ? (
              <div className="flex justify-center pt-2">
                <Button
                  variant="secondary"
                  disabled={discovery.isFetchingNextPage}
                  onClick={() => void discovery.fetchNextPage()}
                >
                  {discovery.isFetchingNextPage ? 'Loading…' : 'Show more'}
                </Button>
              </div>
            ) : null}
          </div>
        )}
      </div>

      <CreatePublicGroupDialog
        open={creating}
        onClose={() => setCreating(false)}
        onCreated={(path) => {
          setCreating(false);
          navigate(path);
        }}
      />
    </main>
  );
}
