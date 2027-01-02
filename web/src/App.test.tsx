import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from './App.tsx';
import { type Gap, formatClock, formatWhen } from './changes.ts';
import { ms } from './replay.ts';
import { change } from './test-changes.ts';
import { testReplay } from './test-replay.ts';

function stubFetch(response: Response | Error) {
  vi.stubGlobal(
    'fetch',
    vi.fn(() =>
      response instanceof Error ? Promise.reject(response) : Promise.resolve(response.clone()),
    ),
  );
}

describe('App', () => {
  it('shows the server version when the server is reachable', async () => {
    stubFetch(Response.json({ status: 'ok', version: '0.0.0' }));
    render(<App />);
    expect(await screen.findByText('Server v0.0.0')).toBeInTheDocument();
  });

  it('says in words when the server is unreachable', async () => {
    stubFetch(new TypeError('Failed to fetch'));
    render(<App />);
    expect(
      await screen.findByText(/Unreachable: No response from the Tidemark server/),
    ).toBeInTheDocument();
  });

  it('switches screens from the navigation', () => {
    stubFetch(new TypeError('Failed to fetch'));
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Sources' }));
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sources');
    expect(screen.getByRole('button', { name: 'Sources' })).toHaveAttribute('aria-current', 'page');
  });

  function stubMe(me: object) {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) =>
        Promise.resolve(
          url === '/v1/me' ? Response.json(me) : Response.json({ status: 'ok', version: '0.0.0' }),
        ),
      ),
    );
  }

  it('names the signed-in user and offers to sign out', async () => {
    stubMe({ signed_in: true, name: 'ana@example.com', admin: false, teams: ['payments'] });
    render(<App />);
    expect(await screen.findByText('ana@example.com')).toBeInTheDocument();
    const signOut = screen.getByRole('button', { name: 'Sign out' });
    expect(signOut.closest('form')).toHaveAttribute('action', '/auth/logout');
  });

  it('says in words when no team gives the user access', async () => {
    stubMe({ signed_in: true, name: 'eve@example.com', admin: false, teams: [] });
    render(<App />);
    expect(await screen.findByText(/No team gives you access yet\./)).toBeInTheDocument();
  });

  it('shows no sign-in controls without sign-in', async () => {
    stubMe({ signed_in: false, admin: true, teams: [] });
    render(<App />);
    expect(await screen.findByText('Server v0.0.0')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Sign out' })).not.toBeInTheDocument();
  });

  it('lists sources with whether they name who, and offline agents in words', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) =>
        Promise.resolve(
          url === '/v1/sources'
            ? Response.json({
                sources: [
                  {
                    source: 'kubernetes',
                    name: 'staging',
                    names_who: false,
                    how: 'No audit log reader, so actors are unknown',
                    last_event: null,
                    last_heard: '2026-12-29T10:00:00Z',
                    offline: true,
                    retention_days: 30,
                  },
                  {
                    source: 'gitlab',
                    names_who: true,
                    how: 'The GitLab user in each webhook',
                    last_event: '2026-12-29T09:00:00Z',
                    offline: false,
                    retention_days: 1,
                  },
                ],
              })
            : Response.json({ status: 'ok', version: '0.0.0' }),
        ),
      ),
    );
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: /^Sources/ }));
    expect(await screen.findByText('Kubernetes staging')).toBeInTheDocument();
    const sources = screen.getByRole('table', { name: 'Sources' });
    expect(within(sources).getByText(/^Offline since/)).toHaveClass('text-failing');
    expect(within(sources).getByText('No')).toHaveClass('text-t3');
    expect(within(sources).getByText('Yes')).not.toHaveClass('text-t3');
    expect(within(sources).getByText('Receiving')).toBeInTheDocument();
    expect(
      within(sources).getByText('No audit log reader, so actors are unknown'),
    ).toBeInTheDocument();
    expect(screen.getByText('None yet')).toBeInTheDocument();
    const agents = screen.getByRole('table', { name: 'Agents' });
    expect(within(agents).getByRole('row', { name: /^staging/ })).toHaveTextContent('Nothing');
    expect(screen.getByText('30 days')).toBeInTheDocument();
    expect(screen.getByText('1 day')).toBeInTheDocument();
  });

  function stubAgentCalls(response: Response) {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) =>
        Promise.resolve(
          url.startsWith('/v1/agent-calls')
            ? response.clone()
            : Response.json({ status: 'ok', version: '0.0.0' }),
        ),
      ),
    );
  }

  it('shows what an agent asked, the reads it made and what it got back', async () => {
    stubAgentCalls(
      Response.json({
        calls: [
          {
            at: '2026-12-30T11:05:00Z',
            agent: 'holmes',
            tool: 'changes_before_alert',
            reads: [
              {
                at: '2026-12-30T11:05:00Z',
                path: '/v1/alerts?since=24h',
                status: 200,
                answer: { alerts: [{ id: 7, name: 'CheckoutErrors' }] },
                answer_bytes: 40,
              },
              {
                at: '2026-12-30T11:05:01Z',
                path: '/v1/alerts/7/causes',
                status: 200,
                answer: {
                  alert: { id: 7, name: 'CheckoutErrors' },
                  causes: [
                    {
                      change_set_id: 'set-1',
                      score: 94,
                      changes: [
                        { id: 'a', summary: 'PAYMENT_TIMEOUT_MS changed', actor: 'unknown' },
                      ],
                      reasons: [{ points: 15, text: 'A config change' }],
                    },
                  ],
                },
                answer_bytes: 300,
              },
            ],
          },
        ],
        truncated: true,
      }),
    );
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Ask an agent' }));
    const row = await screen.findByRole('button', { name: /What changed before CheckoutErrors\?/ });
    expect(row).toHaveTextContent('Asked by holmes with changes_before_alert');
    expect(row).toHaveTextContent('1 likely cause');
    // The latest call is open, with each read's status and size.
    expect(row).toHaveAttribute('aria-expanded', 'true');
    const reads = screen.getByRole('region', { name: 'Reads Tidemark answered' });
    expect(reads).toHaveTextContent('2 reads Tidemark answered');
    expect(within(reads).getByText('GET /v1/alerts/7/causes').closest('li')).toHaveTextContent(
      /200300 B$/,
    );
    const got = screen.getByRole('region', { name: 'What it got back' });
    expect(got).toHaveTextContent('94 points');
    expect(screen.getByText('A config change')).toBeInTheDocument();
    expect(screen.getByText(/Older calls from the last 24 hours/)).toBeInTheDocument();
  });

  it('tells people who are not admins that only admins see agent calls', async () => {
    stubAgentCalls(
      Response.json({ error: 'only admins can see what agents asked' }, { status: 403 }),
    );
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Ask an agent' }));
    expect(await screen.findByText('Only admins can see what agents asked.')).toBeInTheDocument();
  });

  it('says how to connect an agent when none has asked anything', async () => {
    stubAgentCalls(Response.json({ calls: [], truncated: false }));
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Ask an agent' }));
    expect(await screen.findByText(/No agent has asked anything/)).toBeInTheDocument();
  });

  it('labels demo data as sample data', async () => {
    stubFetch(Response.json({ status: 'ok', version: '0.0.0', demo: true }));
    render(<App />);
    expect(await screen.findByText('Sample data · Server v0.0.0')).toBeInTheDocument();
  });
});

describe('Changes screen', () => {
  const demo = [
    change({
      id: 'merge',
      change_set_id: 'release',
      source: 'gitlab',
      summary: 'payments 1.43 merged',
      revisions: ['9f2c4e1'],
      occurred_at: '2026-12-30T02:02:00Z',
    }),
    change({
      id: 'rollout',
      change_set_id: 'release',
      summary: 'Rollout finished',
      revisions: ['9f2c4e1'],
      occurred_at: '2026-12-30T02:06:00Z',
    }),
    change({
      id: 'sg',
      source: 'cloudtrail',
      summary: 'Database port closed',
      actor: 'arn:aws:sts::111122223333:assumed-role/platform-admin/console',
      occurred_at: '2026-12-30T02:11:00Z',
      observed_at: '2026-12-30T02:17:00Z',
    }),
  ];

  function stubRoutes(changes: Response | Error, gaps: Gap[] = []) {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) => {
        if (url === '/healthz')
          return Promise.resolve(Response.json({ status: 'ok', version: '0.0.0' }));
        if (url.startsWith('/v1/gaps') && !(changes instanceof Error))
          return Promise.resolve(Response.json({ gaps }));
        return changes instanceof Error
          ? Promise.reject(changes)
          : Promise.resolve(changes.clone());
      }),
    );
  }

  function openChanges() {
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: /^Changes/ }));
  }

  const rowsOf = () =>
    within(screen.getByRole('table', { name: 'Changes' }))
      .getAllByRole('button')
      .map((r) => r.closest('tr')?.textContent ?? '');

  it('lists change sets newest first and marks changes outside CI', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    expect(
      await screen.findByRole('heading', { name: '3 events in 2 changes, last 2 hours' }),
    ).toBeInTheDocument();
    const rows = rowsOf();
    expect(rows).toEqual([
      expect.stringContaining('Database port closed'),
      expect.stringContaining('payments 1.43 merged'),
    ]);
    expect(rows[0]).toContain('Made outside CI');
    expect(rows[0]).toContain('Arrived 6 min late');
    expect(rows[1]).not.toContain('Made outside CI');
    expect(rows[1]).toContain('GitLab, Kubernetes');
  });

  it('filters by source and by search', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    const source = await screen.findByRole('combobox', { name: 'Source' });
    expect(within(source).getByRole('option', { name: 'AWS (1)' })).toBeInTheDocument();
    fireEvent.change(source, { target: { value: 'cloudtrail' } });
    expect(rowsOf()).toHaveLength(1);
    fireEvent.change(source, { target: { value: 'all' } });
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search changes' }), {
      target: { value: 'payments' },
    });
    expect(rowsOf()).toEqual([expect.stringContaining('payments 1.43 merged')]);
  });

  it('shows the picked change in a drawer: who, why and its events', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    const drawer = await screen.findByRole('complementary', { name: 'Change detail' });
    expect(drawer).toHaveTextContent('Database port closed');
    expect(drawer).toHaveTextContent('AWS delivered this 6 minutes after it happened');
    fireEvent.click(screen.getByRole('button', { name: 'payments 1.43 merged' }));
    expect(drawer).toHaveTextContent('Rollout finished, Kubernetes');
    expect(drawer).toHaveTextContent('One change: these events share 9f2c4e1.');
    expect(drawer).toHaveTextContent('Revision9f2c4e1');
  });

  it('labels changes found late and puts the gap in the list where it was', async () => {
    const late = change({
      id: 'late',
      summary: 'Deployment shop/cart: changed while the agent was offline',
      found_late: true,
      occurred_at: '2026-12-30T02:03:00Z',
    });
    const gap = { cluster: 'kind', from: '2026-12-30T02:01:00Z', to: '2026-12-30T02:08:00Z' };
    stubRoutes(Response.json({ changes: [late] }), [gap]);
    openChanges();
    const said = `The agent for kind was offline from ${formatClock(gap.from)} to ${formatClock(gap.to)}.`;
    expect(await screen.findByRole('status')).toHaveTextContent(said);
    const table = screen.getByRole('table', { name: 'Changes' });
    expect(table).toHaveTextContent(`${said} Changes made then may be missing.`);
    expect(rowsOf()[0]).toContain('Found late');
    expect(screen.getByRole('complementary', { name: 'Change detail' })).toHaveTextContent(
      "Found late: the agent wasn't watching then",
    );
  });

  it('shows gaps even when there are no changes', async () => {
    stubRoutes(Response.json({ changes: [] }), [{ cluster: 'kind', from: '2026-12-30T02:01:00Z' }]);
    openChanges();
    expect(
      await screen.findByText(/^The agent for kind has been offline since/),
    ).toBeInTheDocument();
  });

  it('says in words when changes cannot be loaded', async () => {
    stubRoutes(new TypeError('Failed to fetch'));
    openChanges();
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Could not load changes: No response from the Tidemark server',
    );
  });
});

describe('Replay screen', () => {
  // Replay opens on the timeline; most of these tests read the map.
  beforeEach(() => {
    window.history.replaceState(null, '', '/?view=map');
  });

  /** Every address Replay has fetched. */
  const asked = () => vi.mocked(fetch).mock.calls.map(([url]) => url as string);

  const revoke = change({
    id: 'revoke',
    source: 'cloudtrail',
    kind: 'network',
    summary: 'RevokeSecurityGroupIngress on orders-db-sg',
    actor: 'arn:aws:sts::111122223333:assumed-role/platform-admin/console',
    service: 'orders-db',
    target: { name: 'orders-db-sg' },
    diff: [{ op: 'remove', path: '/ingress/tcp-5432-cluster-nodes' }],
    occurred_at: '2026-12-30T02:11:00Z',
    observed_at: '2026-12-30T02:17:00Z',
  });

  function stubReplay(
    replay: Response,
    changes = [revoke],
    gaps: Gap[] = [],
    health: unknown = { spans: [], workloads: [] },
    links: unknown[] = [],
    alerts: unknown[] = [],
    causes: unknown[] = [],
  ) {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string, init?: RequestInit) => {
        if (url === '/healthz')
          return Promise.resolve(Response.json({ status: 'ok', version: '0.0.0', demo: true }));
        if (url === '/v1/demo/replay') return Promise.resolve(replay.clone());
        if (url.endsWith('/findings') && init?.method === 'POST') {
          const said = JSON.parse(init.body as string) as Record<string, unknown>;
          return Promise.resolve(
            Response.json(
              { ...said, recorded_by: 'ana@example.com', recorded_at: '2026-12-30T12:00:00Z' },
              { status: 201 },
            ),
          );
        }
        if (url.startsWith('/v1/gaps')) return Promise.resolve(Response.json({ gaps }));
        if (url.startsWith('/v1/health-spans')) return Promise.resolve(Response.json(health));
        if (url === '/v1/service-links') return Promise.resolve(Response.json({ links }));
        if (url.endsWith('/causes')) return Promise.resolve(Response.json({ causes }));
        if (url.startsWith('/v1/alerts')) return Promise.resolve(Response.json({ alerts }));
        return Promise.resolve(Response.json({ changes }));
      }),
    );
  }

  it('opens where the latest alert fired', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    expect(await screen.findByRole('button', { name: /^orders-db-sg/ })).toHaveTextContent(
      'Port 5432 closed',
    );
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('Checkout is failing');
  });

  it('opens on the timeline of the alert, and switches to the map and back', async () => {
    window.history.replaceState(null, '', '/');
    stubReplay(Response.json(testReplay));
    render(<App />);

    expect(
      await screen.findByRole('heading', { name: 'What we changed, what it did' }),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Timeline', pressed: true })).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Alert' })).toHaveDisplayValue(
      /Checkout is failing/,
    );
    const rail = screen.getByRole('region', { name: 'What we changed, what it did' });
    expect(
      within(rail).getByText('RevokeSecurityGroupIngress on orders-db-sg'),
    ).toBeInTheDocument();
    const sg = screen.getByRole('list', { name: 'orders-db-sg health' });
    expect(
      within(sg)
        .getAllByRole('listitem')
        .map((i) => i.textContent),
    ).toContainEqual(expect.stringContaining('Port 5432 closed'));
    const log = screen.getByRole('region', { name: 'Event log' });
    expect(log).toHaveTextContent('fired: Checkout is failing');
    // checkout's column says what it depends on, as the map's arrows would.
    expect(within(rail).getByText('depends on orders-db')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Map' }));
    expect(await screen.findByRole('button', { name: /^orders-db-sg/ })).toBeInTheDocument();
    expect(window.location.search).toContain('view=map');
    fireEvent.click(screen.getByRole('button', { name: 'Timeline' }));
    expect(
      await screen.findByRole('heading', { name: 'What we changed, what it did' }),
    ).toBeInTheDocument();
    expect(window.location.search).not.toContain('view=map');
  });

  it('shows what is picked on the timeline, from the rail or the log', async () => {
    stubReplay(Response.json(testReplay));
    window.history.replaceState(null, '', '/?screen=replay');
    render(<App />);
    const rail = await screen.findByRole('region', { name: 'What we changed, what it did' });
    // The test alert has no causes, so nothing is picked to start with.
    expect(screen.queryByRole('region', { name: 'Picked' })).not.toBeInTheDocument();

    const row = within(rail).getByRole('button', {
      name: /RevokeSecurityGroupIngress on orders-db-sg/,
    });
    fireEvent.click(row);
    expect(row).toHaveAttribute('aria-pressed', 'true');
    let picked = screen.getByRole('region', { name: 'Picked' });
    expect(picked).toHaveTextContent('Change');
    expect(picked).toHaveTextContent('RevokeSecurityGroupIngress on orders-db-sg');
    // Someone changed it by hand, with no pipeline behind it, and the card says so.
    expect(picked).toHaveTextContent('Made outside CI');

    // A stretch of health says what happened and which changes came just before.
    fireEvent.click(
      within(rail).getByRole('button', { name: /^orders-db-sg failing from .*Port 5432 closed/ }),
    );
    picked = screen.getByRole('region', { name: 'Picked' });
    expect(picked).toHaveTextContent('Failing');
    expect(picked).toHaveTextContent('Changes in the 10 minutes before:');
    expect(row).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(
      within(picked).getByRole('button', { name: /RevokeSecurityGroupIngress on orders-db-sg/ }),
    );
    expect(row).toHaveAttribute('aria-pressed', 'true');

    // The log marks the same change, and picking it again lets it go.
    const log = screen.getByRole('region', { name: 'Event log' });
    const line = within(log).getByRole('button', {
      name: /RevokeSecurityGroupIngress on orders-db-sg/,
    });
    expect(line).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(line);
    expect(screen.queryByRole('region', { name: 'Picked' })).not.toBeInTheDocument();

    // The alert's story copies as Markdown for a postmortem, whatever the filter.
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    fireEvent.click(within(log).getByRole('button', { name: 'Copy as Markdown' }));
    expect(await within(log).findByText('Copied as Markdown')).toBeInTheDocument();
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining('## Checkout is failing'));
    // Its link opens this alert's timeline, though Replay was opened without one.
    expect(writeText).toHaveBeenCalledWith(
      expect.stringContaining('?screen=replay&t=2026-12-30T02%3A16%3A00Z&node=checkout'),
    );
    expect(writeText).toHaveBeenCalledWith(
      expect.stringContaining('| Made outside CI, Arrived 6 min late |'),
    );

    // The risky filter keeps only changes worth a second look.
    fireEvent.click(within(log).getByRole('button', { name: 'risky' }));
    expect(log).toHaveTextContent('RevokeSecurityGroupIngress on orders-db-sg');
    expect(log).toHaveTextContent('Made outside CI');
    expect(log).not.toHaveTextContent('fired: Checkout is failing');
  });

  it('draws a box per app that says in words when something in it fails', async () => {
    stubReplay(
      Response.json({
        ...testReplay,
        services: testReplay.services.map((s) => (s.column === 0 ? s : { ...s, project: 'store' })),
      }),
    );
    render(<App />);
    const app = await screen.findByRole('region', { name: 'App store' });
    expect(app).toHaveTextContent('Failing');
  });

  it('names the areas of an app, with its cluster and its AWS region and account', async () => {
    stubReplay(
      Response.json({
        ...testReplay,
        services: testReplay.services.map((s) => ({
          ...s,
          project: 'store',
          ...(s.column === 0
            ? { account: '111122223333', region: 'eu-west-1' }
            : { cluster: 'prod-eu-1' }),
        })),
      }),
    );
    render(<App />);
    await screen.findByRole('region', { name: 'App store' });
    expect(screen.getByRole('group', { name: 'Kubernetes in store' })).toHaveTextContent(
      'Kubernetesprod-eu-1',
    );
    expect(screen.getByRole('group', { name: 'AWS in store' })).toHaveTextContent(
      'AWSeu-west-1, 111122223333',
    );
  });

  it('draws every link from what calls toward what it calls, never back', async () => {
    stubReplay(
      Response.json({
        ...testReplay,
        services: testReplay.services.map((s) => ({
          ...s,
          project: s.id === 'checkout' ? 'store' : 'data',
        })),
      }),
    );
    render(<App />);
    await screen.findByRole('region', { name: 'App store' });
    const map = screen.getByRole('region', { name: 'Service map' });
    const shapes = Array.from(map.querySelectorAll('path[marker-end]')).map(
      (path) => path.getAttribute('d') ?? '',
    );
    expect(shapes.length).toBeGreaterThan(0);
    // Every link is one curve that ends right of where it starts.
    for (const d of shapes) {
      expect(d).toMatch(/^M [\d.-]+ [\d.-]+ C( [\d.-]+){6}$/);
      const numbers = d.slice(2).replace('C ', '').split(' ').map(Number);
      expect(numbers.at(-2)).toBeGreaterThan(numbers[0] ?? Infinity);
    }
  });

  it('draws what went wrong and its neighbours, and everything on asking', async () => {
    stubReplay(
      Response.json({
        ...testReplay,
        services: [
          ...testReplay.services,
          {
            id: 'search',
            name: 'search',
            kind: 'Deployment in shop',
            column: 1,
            row: 0,
            healthy: '2 of 2 ready',
          },
        ],
      }),
    );
    render(<App />);
    await screen.findByRole('button', { name: /^orders-db-sg/ });
    expect(screen.queryByRole('button', { name: /^search/ })).not.toBeInTheDocument();
    expect(screen.getByText(/1 more hidden/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Show all' }));
    expect(screen.getByRole('button', { name: /^search/ })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Only what went wrong' }));
    expect(screen.queryByRole('button', { name: /^search/ })).not.toBeInTheDocument();
  });

  it('lists what needs attention and picks a card from the list', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    fireEvent.click(
      await screen.findByRole('button', {
        name: /^Show what needs attention: \d+ failing/,
      }),
    );
    const panel = screen.getByRole('region', { name: 'Needs attention' });
    expect(panel).toHaveTextContent('Needs attention at');
    fireEvent.click(within(panel).getByRole('button', { name: /^checkout, Failing/ }));
    expect(screen.getByRole('button', { name: /^checkout/, pressed: true })).toBeInTheDocument();
  });

  it('lists every change to the picked card, later ones marked', async () => {
    stubReplay(Response.json(testReplay), [revoke]);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^orders-db-sg/ }));
    const details = screen.getByRole('complementary', { name: 'Details of orders-db-sg' });
    const list = within(details).getByRole('region', { name: 'Changes to orders-db-sg' });
    expect(list).toHaveTextContent('RevokeSecurityGroupIngress');
    expect(within(details).getByRole('link', { name: 'Open in Changes' })).toHaveAttribute(
      'href',
      '?screen=changes',
    );
  });

  it('fades the other apps when one is chosen', async () => {
    stubReplay(
      Response.json({
        ...testReplay,
        services: testReplay.services.map((s) => ({
          ...s,
          project: s.id === 'checkout' || s.id === 'web' ? 'store' : 'data',
        })),
      }),
    );
    render(<App />);
    fireEvent.change(await screen.findByRole('combobox', { name: 'App' }), {
      target: { value: 'store' },
    });
    expect(screen.getByRole('region', { name: 'App data' })).toHaveClass('opacity-40');
    expect(screen.getByRole('region', { name: 'App store' })).not.toHaveClass('opacity-40');
  });

  it('plays from the start of the incident when opened at the alert', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: 'Play from start' }));
    expect(screen.getByRole('button', { name: /^orders-db-sg/ })).toHaveTextContent(
      'Port 5432 open',
    );
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('All services are healthy');
    expect(screen.getByRole('button', { name: 'Pause' })).toBeInTheDocument();
  });

  it('steps back to the event before the alert', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const slider = await screen.findByRole<HTMLInputElement>('slider', {
      name: 'Time in the incident',
    });
    const before = Number(slider.value);
    fireEvent.click(screen.getByRole('button', { name: 'Previous event' }));
    expect(Number(slider.value)).toBeLessThan(before);
  });

  it('plays with Space and steps with the arrow keys', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const slider = await screen.findByRole<HTMLInputElement>('slider', {
      name: 'Time in the incident',
    });
    const before = Number(slider.value);
    fireEvent.keyDown(document.body, { key: 'ArrowLeft' });
    expect(Number(slider.value)).toBeLessThan(before);
    fireEvent.keyDown(document.body, { key: ' ' });
    expect(screen.getByRole('button', { name: 'Pause' })).toBeInTheDocument();
    fireEvent.keyDown(document.body, { key: ' ' });
    expect(screen.queryByRole('button', { name: 'Pause' })).not.toBeInTheDocument();
  });

  it('shows failing services and the alert when the slider moves into the outage', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    fireEvent.change(slider, { target: { value: String(ms('2026-12-30T02:17:00Z')) } });
    expect(screen.getByRole('button', { name: /^orders-db-sg/ })).toHaveTextContent(
      'Port 5432 closed',
    );
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('Checkout is failing');
  });

  it('jumps to a change from its marker and shows its diff', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const slider = await screen.findByRole('region', { name: 'Time slider' });
    fireEvent.click(within(slider).getByRole('button', { name: /RevokeSecurityGroupIngress/ }));
    expect(screen.getByRole('button', { name: /^orders-db-sg/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    const panel = screen.getByRole('complementary', { name: 'Details of orders-db-sg' });
    expect(panel).toHaveTextContent('- ingress.tcp-5432-cluster-nodes');
    expect(panel).toHaveTextContent('by platform-admin');
  });

  it('replays changes alone without the demo', async () => {
    stubReplay(
      Response.json({ error: 'there is no replay without recorded health yet' }, { status: 404 }),
    );
    render(<App />);
    expect(await screen.findByRole('heading', { level: 2 })).toHaveTextContent(
      "Health isn't collected yet",
    );
    expect(screen.getByRole('button', { name: /^orders-db/ })).toHaveTextContent('1 change');
  });

  it('adds what the services file says a service depends on', async () => {
    stubReplay(
      Response.json({ error: 'there is no replay without recorded health yet' }, { status: 404 }),
      [revoke],
      [],
      { spans: [], workloads: [] },
      [{ from: 'orders-db', to: 'orders-rds' }],
    );
    render(<App />);
    expect(await screen.findByRole('button', { name: /^orders-rds/ })).toHaveTextContent(
      'Nothing recorded',
    );
  });

  it('shows an alert Alertmanager sent', async () => {
    const firedAt = new Date(Date.now() - 10 * 60_000).toISOString();
    stubReplay(
      Response.json({ error: 'not found' }, { status: 404 }),
      [],
      [],
      { spans: [], workloads: [] },
      [],
      [
        {
          id: 7,
          source: 'alertmanager',
          name: 'OrdersDown',
          summary: 'Orders is failing its health check',
          service: 'orders',
          started_at: firedAt,
        },
      ],
      [
        {
          change_set_id: 'set-1',
          score: 71,
          late: true,
          reasons: [
            { rule: 'same_service', points: 50, text: 'Changed orders, the service that alerted' },
            { rule: 'recency', points: 21, text: '2 minutes before the alert' },
          ],
          changes: [
            change({
              id: 'c1',
              service: 'orders',
              summary: 'ConfigMap orders-config: pool 20 → 2',
            }),
          ],
        },
      ],
    );
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    fireEvent.change(slider, { target: { value: String(Date.now() - 60_000) } });
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent(
      'Orders is failing its health check',
    );
    expect(screen.getByRole('button', { name: /^orders/ })).toHaveTextContent('Named in an alert');
    await waitFor(() => {
      expect(screen.getByRole('heading', { level: 2 }).nextSibling).toHaveTextContent(
        'Most likely: ConfigMap orders-config: pool 20 → 2',
      );
    });
    // The map leaves the ranking to the timeline and the Alerts screen.
    expect(screen.queryByRole('list', { name: 'Likely causes' })).not.toBeInTheDocument();
    expect(screen.getByRole('region', { name: 'Time slider' })).toHaveTextContent(
      'Alertmanager alert fired: Orders is failing its health check',
    );
    expect(screen.getByText(/^Alertmanager alert fired at /)).toBeInTheDocument();

    // Open alert shows it on the Alerts screen, which answers first, then
    // ranks the causes with their points.
    fireEvent.click(screen.getByRole('button', { name: 'Open alert' }));
    const answer = await screen.findByRole('region', { name: 'Most likely cause' });
    // The region shows a loading line until the causes arrive.
    expect(await within(answer).findByLabelText('71 points')).toBeInTheDocument();
    expect(answer).toHaveTextContent('ConfigMap orders-config: pool 20 → 2');
    const ranked = screen.getByRole('list', { name: 'Likely causes, ranked' });
    const first = within(ranked).getByRole('button', { name: /orders-config/ });
    expect(first).toHaveAttribute('aria-pressed', 'true');
    expect(first).toHaveTextContent('Changed orders, the service that alerted +50');
    expect(first).toHaveTextContent('Arrived late');

    // The State and Tool filters narrow the list.
    const list = screen.getByRole('region', { name: 'Alerts' });
    expect(list).toHaveTextContent('Firing');
    fireEvent.change(screen.getByRole('combobox', { name: 'State' }), {
      target: { value: 'resolved' },
    });
    expect(list).toHaveTextContent('No alerts match these filters.');
    fireEvent.change(screen.getByRole('combobox', { name: 'State' }), { target: { value: '' } });
    expect(
      within(screen.getByRole('combobox', { name: 'Tool' })).getByRole('option', {
        name: 'Alertmanager',
      }),
    ).toBeInTheDocument();
  });

  it('replays the 2 hours around an older moment, and goes back to now', async () => {
    const hour = 60 * 60_000;
    const at = new Date(Math.floor((Date.now() - 3 * 24 * hour) / 60_000) * 60_000).toISOString();
    window.history.replaceState(null, '', `/?view=map&screen=replay&t=${at}`);
    stubReplay(Response.json({ error: 'not found' }, { status: 404 }), [
      change({ id: 'old', service: 'orders', summary: 'ConfigMap orders-config', occurred_at: at }),
    ]);
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    expect(slider).toHaveValue(String(ms(at)));
    const since = new Date(ms(at) - hour).toISOString();
    const until = new Date(ms(at) + hour + 1).toISOString();
    expect(asked()).toContain(
      `/v1/changes?${new URLSearchParams({ since, until, limit: '1000' }).toString()}`,
    );
    expect(asked()).toContain(`/v1/alerts?${new URLSearchParams({ since, until }).toString()}`);

    fireEvent.click(screen.getByRole('button', { name: 'Back to now' }));
    await waitFor(() => {
      expect(asked()).toContain('/v1/changes?since=2h&limit=1000');
    });
    expect(await screen.findByRole('slider', { name: 'Time in the incident' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Back to now' })).not.toBeInTheDocument();
  });

  it('goes to a time picked on Replay', async () => {
    stubReplay(Response.json({ error: 'not found' }, { status: 404 }), [
      change({ id: 'now', service: 'orders', summary: 'ConfigMap orders-config' }),
    ]);
    render(<App />);
    const picker = await screen.findByLabelText('Go to a time');
    fireEvent.change(picker, { target: { value: '2026-12-20T09:30' } });
    fireEvent.click(screen.getByRole('button', { name: 'Go' }));
    const at = new Date('2026-12-20T09:30').getTime();
    await waitFor(() => {
      expect(asked()).toContain(
        `/v1/alerts?${new URLSearchParams({
          since: new Date(at - 60 * 60_000).toISOString(),
          until: new Date(at + 60 * 60_000 + 1).toISOString(),
        }).toString()}`,
      );
    });
    expect(window.location.search).toContain(`t=${encodeURIComponent(new Date(at).toISOString())}`);
  });

  it('records what caused an alert and how it was resolved', async () => {
    const firedAt = new Date(Date.now() - 10 * 60_000).toISOString();
    const pool = change({
      id: 'c1',
      service: 'orders',
      summary: 'ConfigMap orders-config: pool 20 → 2',
    });
    stubReplay(
      Response.json({ error: 'not found' }, { status: 404 }),
      [],
      [],
      { spans: [], workloads: [] },
      [],
      [
        {
          id: 7,
          source: 'alertmanager',
          name: 'OrdersDown',
          summary: 'Orders is failing its health check',
          service: 'orders',
          started_at: firedAt,
          finding: {
            cause: 'Not sure yet',
            recorded_by: 'agent:claude',
            recorded_at: firedAt,
          },
        },
      ],
      [{ change_set_id: 'set-1', score: 71, late: false, reasons: [], changes: [pool] }],
    );
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Alerts/ }));
    const what = await screen.findByRole('region', { name: 'Cause and resolution' });
    expect(what).toHaveTextContent('Not sure yet');
    expect(what).toHaveTextContent('Recorded by agent:claude');

    fireEvent.click(within(what).getByRole('button', { name: 'Record what happened' }));
    fireEvent.click(
      await within(what).findByRole('radio', { name: 'ConfigMap orders-config: pool 20 → 2' }),
    );
    fireEvent.change(within(what).getByLabelText('How it was resolved'), {
      target: { value: 'Set the pool back to 20' },
    });
    fireEvent.click(within(what).getByRole('button', { name: 'Save' }));

    // The form closes once the finding is saved, and shows what was recorded.
    await within(what).findByRole('button', { name: 'Record what happened' });
    expect(what).toHaveTextContent('Set the pool back to 20');
    expect(what).toHaveTextContent('ConfigMap orders-config: pool 20 → 2');
    expect(what).toHaveTextContent('Recorded by ana@example.com');
    const posted = vi
      .mocked(fetch)
      .mock.calls.find(([url, init]) => url === '/v1/alerts/7/findings' && init?.method === 'POST');
    expect(JSON.parse(posted?.[1]?.body as string)).toEqual({
      cause_change: 'c1',
      resolution: 'Set the pool back to 20',
    });
  });

  it('puts a month of incidents on a calendar, and prints a report of them', async () => {
    const now = new Date();
    const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const at = (minutes: number) => new Date(midnight + minutes * 60_000).toISOString();
    const pool = change({
      id: 'c1',
      service: 'orders',
      summary: 'ConfigMap orders-config: pool 20 → 2',
    });
    const alert = (id: number, from: number, to: number) => ({
      id,
      source: 'alertmanager',
      name: `Orders${String(id)}`,
      summary: `Orders alert ${String(id)}`,
      service: 'orders',
      started_at: at(from),
      ended_at: at(to),
    });
    stubReplay(
      Response.json({ error: 'not found' }, { status: 404 }),
      [],
      [],
      { spans: [], workloads: [] },
      [],
      [alert(7, 0, 25), alert(8, 10, 20)],
      [{ change_set_id: 'set-1', score: 71, late: false, reasons: [], changes: [pool] }],
    );
    const print = vi.fn();
    vi.stubGlobal('print', print);
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Incidents/ }));
    const calendar = await screen.findByRole('table', { name: 'Calendar' });
    expect(asked()).toContain(
      `/v1/alerts?${new URLSearchParams({
        since: new Date(now.getFullYear(), now.getMonth(), 1).toISOString(),
        until: new Date(now.getFullYear(), now.getMonth() + 1, 1).toISOString(),
      }).toString()}`,
    );
    // The two overlapping alerts make one incident.
    fireEvent.click(within(calendar).getByRole('button', { name: /^orders/ }));
    const incident = screen.getByRole('region', { name: 'Incident' });
    expect(incident).toHaveTextContent('after 25 min');
    expect(incident).toHaveTextContent('Orders alert 7');
    expect(incident).toHaveTextContent('Orders alert 8');
    expect(
      await within(incident).findByText('ConfigMap orders-config: pool 20 → 2'),
    ).toBeInTheDocument();
    expect(
      within(incident).getByRole('region', { name: 'Cause and resolution' }),
    ).toBeInTheDocument();

    const report = screen.getByRole('region', { name: 'Report' });
    expect(report).toHaveTextContent('1 incident. 0 with a recorded cause');
    expect(report).toHaveTextContent('Likely: ConfigMap orders-config: pool 20 → 2');
    fireEvent.click(screen.getByRole('button', { name: 'Print or save as PDF' }));
    expect(print).toHaveBeenCalled();
  });

  it('keeps a busy day to a few lines and opens the rest on request', async () => {
    const now = new Date();
    const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const at = (minutes: number) => new Date(midnight + minutes * 60_000).toISOString();
    // Five services, each alerting on its own, make five incidents on one day.
    const alerts = [0, 1, 2, 3, 4].map((n) => ({
      id: n + 1,
      source: 'alertmanager',
      name: `Down${String(n)}`,
      summary: `Service ${String(n)} down`,
      service: `svc-${String(n)}`,
      started_at: at(n * 10),
      ended_at: at(n * 10 + 5),
    }));
    stubReplay(
      Response.json({ error: 'not found' }, { status: 404 }),
      [],
      [],
      { spans: [], workloads: [] },
      [],
      alerts,
      [],
    );
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: /^Incidents/ }));
    const calendar = await screen.findByRole('table', { name: 'Calendar' });
    expect(within(calendar).getAllByRole('button', { name: /^svc-/ })).toHaveLength(2);
    fireEvent.click(within(calendar).getByRole('button', { name: '3 more' }));
    expect(within(calendar).getAllByRole('button', { name: /^svc-/ })).toHaveLength(5);
    fireEvent.click(within(calendar).getByRole('button', { name: 'Show fewer' }));
    expect(within(calendar).getAllByRole('button', { name: /^svc-/ })).toHaveLength(2);
  });

  it('opens at the present when nothing alerted, even after an earlier failure', async () => {
    const now = new Date();
    const minutesAgo = (m: number) => new Date(now.getTime() - m * 60_000).toISOString();
    const server = {
      cluster: 'prod',
      namespace: 'ops',
      workload_kind: 'StatefulSet',
      workload: 'tidemark',
      service: 'tidemark',
    };
    // A restart during an upgrade, 40 minutes ago, that has since recovered.
    stubReplay(Response.json({ error: 'not found' }, { status: 404 }), [], [], {
      spans: [
        {
          ...server,
          status: 'failing',
          text: '0 of 1 ready',
          from: minutesAgo(40),
          to: minutesAgo(39),
        },
      ],
      workloads: [{ ...server, status: 'healthy', text: '1 of 1 ready', since: minutesAgo(39) }],
    });
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    expect(Number((slider as HTMLInputElement).value)).toBe(Number(slider.getAttribute('max')));
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('All services are healthy');
  });

  it('shows a failing workload from the health an agent reported', async () => {
    const now = new Date();
    const minutesAgo = (m: number) => new Date(now.getTime() - m * 60_000).toISOString();
    const checkout = {
      cluster: 'prod',
      namespace: 'shop',
      workload_kind: 'Deployment',
      workload: 'checkout',
      service: 'checkout',
    };
    stubReplay(Response.json({ error: 'not found' }, { status: 404 }), [], [], {
      spans: [
        { ...checkout, status: 'failing', text: '0 of 3 ready: BackOff', from: minutesAgo(5) },
      ],
      workloads: [
        { ...checkout, status: 'failing', text: '0 of 3 ready: BackOff', since: minutesAgo(5) },
      ],
    });
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    fireEvent.change(slider, { target: { value: String(Date.parse(minutesAgo(1))) } });
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('1 service not healthy');
    expect(screen.getByRole('button', { name: /^checkout/ })).toHaveTextContent(
      '0 of 3 ready: BackOff',
    );
  });

  it('draws agent gaps on the changes row', async () => {
    const gap = { cluster: 'kind', from: '2026-12-30T02:12:00Z', to: '2026-12-30T02:14:00Z' };
    stubReplay(Response.json(testReplay), [revoke], [gap]);
    render(<App />);
    expect(
      await screen.findByRole('img', {
        name: `The agent for kind was offline from ${formatClock(gap.from)} to ${formatClock(gap.to)}.`,
      }),
    ).toBeInTheDocument();
  });

  it('says there is nothing to replay when there are no changes and no demo', async () => {
    stubReplay(
      Response.json({ error: 'there is no replay without recorded health yet' }, { status: 404 }),
      [],
    );
    render(<App />);
    expect(await screen.findByText(/^No changes or alerts in the last 2 hours/)).toHaveTextContent(
      'start the server with --demo to see a sample incident.',
    );
  });

  it('opens at the moment and service a link names', async () => {
    window.history.replaceState(
      null,
      '',
      '/?view=map&screen=replay&t=2026-12-30T02:20:00.000Z&node=orders-db-sg',
    );
    stubReplay(Response.json(testReplay));
    render(<App />);
    expect(await screen.findByRole('button', { name: /^orders-db-sg/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('slider', { name: 'Time in the incident' })).toHaveValue(
      String(ms('2026-12-30T02:20:00Z')),
    );
    expect(screen.getByRole('button', { name: /^orders-db-sg/ })).toHaveTextContent('Failing');
  });

  it('dates the times of a replay from another day', async () => {
    window.history.replaceState(null, '', '/?view=map&screen=replay&t=2026-12-30T02:20:00.000Z');
    stubReplay(Response.json(testReplay));
    render(<App />);
    const at = formatWhen('2026-12-30T02:20:00.000Z');
    expect(at).not.toBe(formatClock('2026-12-30T02:20:00.000Z'));
    expect(await screen.findByRole('slider', { name: 'Time in the incident' })).toHaveAttribute(
      'aria-valuetext',
      at,
    );
    expect(screen.getAllByText(at).length).toBeGreaterThan(0);
  });

  it('keeps the incident after it resolves', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const slider = await screen.findByRole('slider', { name: 'Time in the incident' });
    fireEvent.change(slider, { target: { value: String(ms('2026-12-30T02:28:00Z')) } });
    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent(
      'Resolved: Checkout is failing',
    );
    fireEvent.click(screen.getByRole('button', { name: /^Alerts/ }));
    expect(await screen.findByRole('region', { name: 'Most likely cause' })).toHaveTextContent(
      "This alert wasn't stored",
    );
  });

  it("opens a card's details over the map, and closes them on a second click", async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const card = await screen.findByRole('button', { name: /^orders-db-sg/ });
    fireEvent.click(card);
    const details = screen.getByRole('complementary', { name: 'Details of orders-db-sg' });
    expect(details).toHaveTextContent('Failing: Port 5432 closed');
    fireEvent.click(card);
    expect(
      screen.queryByRole('complementary', { name: 'Details of orders-db-sg' }),
    ).not.toBeInTheDocument();
  });

  it('counts changes in the sidebar and tells how an alert spread', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    const nav = screen.getByRole('navigation', { name: 'Screens' });
    await waitFor(() => {
      expect(within(nav).getByRole('button', { name: /^Changes/ })).toHaveTextContent('Changes1');
    });
    fireEvent.click(within(nav).getByRole('button', { name: /^Alerts/ }));
    const spread = await screen.findByRole('region', { name: 'How it spread' });
    const steps = within(spread)
      .getAllByRole('listitem')
      .map((li) => li.textContent);
    expect(steps[0]).toContain('orders-db-sg');
    expect(steps[0]).toContain('Port 5432 closed');
    expect(steps.some((step) => step.includes('AlertCheckout is failing'))).toBe(true);
    expect(steps.at(-1)).toContain('Resolved: Checkout is failing');
  });

  it('opens at a change from "Replay from here" on the Changes screen', async () => {
    stubReplay(Response.json(testReplay));
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Changes' }));
    fireEvent.click(await screen.findByRole('button', { name: /RevokeSecurityGroupIngress/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Replay from here' }));
    expect(await screen.findByRole('button', { name: /^orders-db-sg/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('slider', { name: 'Time in the incident' })).toHaveValue(
      String(ms('2026-12-30T02:11:00Z')),
    );
  });
});
