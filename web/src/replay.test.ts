import { describe, expect, it } from 'vitest';
import {
  worthShowing,
  alertAt,
  alertSpans,
  chainBetween,
  deploysOf,
  diffLines,
  eventsOf,
  failureOrder,
  fitWindow,
  foldedWidth,
  groupedByProject,
  incidentAt,
  layOut,
  layOutByProject,
  ms,
  nodeName,
  nodeFor,
  nodeForSet,
  placeMarkers,
  replayFromChanges,
  statusAt,
  upstreamOf,
  windowFor,
  withOwners,
} from './replay.ts';
import { areaOf, areasOf, type Geometry } from './ReplayScreen.tsx';
import { change } from './test-changes.ts';
import { testReplay } from './test-replay.ts';

const sg = testReplay.services[0];
if (!sg) throw new Error('the test replay has a security group');

describe('eventsOf', () => {
  it('lists changes with who made them, alerts and health changes, oldest first', () => {
    const events = eventsOf(testReplay, [
      change({
        id: 'a',
        source: 'cloudtrail',
        target: { name: 'orders-db-sg' },
        actor: 'platform-admin',
        summary: 'RevokeSecurityGroupIngress',
        occurred_at: '2026-12-30T02:10:00Z',
      }),
    ]);
    expect(events.slice(0, 2).map((e) => [e.kind, e.text, e.who, e.node])).toEqual([
      ['change', 'RevokeSecurityGroupIngress', 'platform-admin', 'orders-db-sg'],
      ['failing', 'orders-db-sg: Port 5432 closed', undefined, 'orders-db-sg'],
    ]);
    const kinds = events.map((e) => e.kind);
    expect(kinds).toContain('alert');
    expect(kinds).toContain('resolved');
    expect(events.find((e) => e.kind === 'recovered')?.text).toBe('orders-db-sg recovered');
    // checkout's spans run back to back, so it recovers once, at the end of the last.
    expect(events.filter((e) => e.kind === 'recovered' && e.node === 'checkout')).toHaveLength(1);
  });
});

describe('fitWindow', () => {
  it('narrows a long window to its events, with room either side', () => {
    const long = { ...testReplay, start: '2026-12-30T00:30:00Z' };
    const { from, to } = fitWindow(long, eventsOf(long, []));
    expect(new Date(from).toISOString()).toBe('2026-12-30T02:07:00.000Z');
    expect(new Date(to).toISOString()).toBe('2026-12-30T02:30:00.000Z');
  });

  it('keeps the whole window when the events fill most of it', () => {
    const { from, to } = fitWindow(testReplay, eventsOf(testReplay, []));
    expect([from, to]).toEqual([ms(testReplay.start), ms(testReplay.end)]);
  });
});

describe('statusAt', () => {
  it('includes a span from its start and excludes its end', () => {
    expect(statusAt(testReplay, sg, ms('2026-12-30T02:10:59Z')).status).toBe('healthy');
    expect(statusAt(testReplay, sg, ms('2026-12-30T02:11:00Z'))).toEqual({
      status: 'failing',
      text: 'Port 5432 closed',
    });
    expect(statusAt(testReplay, sg, ms('2026-12-30T02:24:00Z'))).toEqual({
      status: 'healthy',
      text: 'Port 5432 open',
    });
  });
});

describe('alertAt', () => {
  it('is active from when it fires until it resolves', () => {
    expect(alertAt(testReplay, ms('2026-12-30T02:15:59Z'))).toBeUndefined();
    expect(alertAt(testReplay, ms('2026-12-30T02:16:00Z'))?.title).toBe('Checkout is failing');
    expect(alertAt(testReplay, ms('2026-12-30T02:27:00Z'))).toBeUndefined();
  });
});

describe('alertSpans', () => {
  const at = (time: string) => ms(`2026-12-30T${time}Z`);
  const alert = (fired: string, resolved?: string) => ({
    service: 'checkout',
    title: 'Checkout is failing',
    fired_at: `2026-12-30T${fired}Z`,
    ...(resolved === undefined ? {} : { resolved_at: `2026-12-30T${resolved}Z` }),
  });
  const spans = (alerts: ReturnType<typeof alert>[]) =>
    alertSpans({ ...testReplay, alerts }, at('02:00:00'), at('02:30:00'));

  it('shades overlapping alerts once, so the shade never deepens', () => {
    expect(
      spans([alert('02:05:00', '02:12:00'), alert('02:10:00', '02:20:00'), alert('02:11:00')]),
    ).toEqual([{ from: at('02:05:00'), to: at('02:30:00') }]);
  });

  it('keeps alerts that never overlap apart', () => {
    expect(spans([alert('02:20:00', '02:25:00'), alert('02:05:00', '02:10:00')])).toEqual([
      { from: at('02:05:00'), to: at('02:10:00') },
      { from: at('02:20:00'), to: at('02:25:00') },
    ]);
  });

  it('clips to the window and leaves out alerts outside it', () => {
    expect(
      spans([alert('01:50:00', '02:04:00'), alert('01:00:00', '01:10:00'), alert('02:31:00')]),
    ).toEqual([{ from: at('02:00:00'), to: at('02:04:00') }]);
  });
});

describe('incidentAt', () => {
  it('keeps the last alert that fired after it resolves', () => {
    expect(incidentAt(testReplay, ms('2026-12-30T02:15:59Z'))).toBeUndefined();
    expect(incidentAt(testReplay, ms('2026-12-30T02:29:00Z'))?.title).toBe('Checkout is failing');
  });
});

describe('chainBetween and upstreamOf', () => {
  const links = [
    ['sg', 'db'],
    ['db', 'checkout'],
    ['payments', 'checkout'],
    ['checkout', 'web'],
  ] as const;

  it('follows links down from a cause to the service that alerted', () => {
    expect(chainBetween(links, 'sg', 'web')).toEqual(
      new Set(['sg>db', 'db>checkout', 'checkout>web']),
    );
    expect(chainBetween(links, 'web', 'sg')).toEqual(new Set());
    expect(chainBetween(links, 'web', 'web')).toEqual(new Set());
  });

  it('lists what is upstream of a service, with the path down to it', () => {
    expect(upstreamOf(links, 'checkout')).toEqual(
      new Map([
        ['db', ['db', 'checkout']],
        ['payments', ['payments', 'checkout']],
        ['sg', ['sg', 'db', 'checkout']],
      ]),
    );
  });
});

describe('nodeFor', () => {
  it('matches the target name before the service', () => {
    const revoke = change({ id: 'a', service: 'orders-db', target: { name: 'orders-db-sg' } });
    expect(nodeFor(testReplay, revoke)?.id).toBe('orders-db-sg');
    const parameter = change({
      id: 'b',
      service: 'orders-db',
      target: { name: 'orders-db-params' },
    });
    expect(nodeFor(testReplay, parameter)?.id).toBe('orders-db');
    expect(nodeFor(testReplay, change({ id: 'c', service: 'billing' }))).toBeUndefined();
  });
});

describe('nodeForSet', () => {
  it('puts a merge and its rollout on the service, not the repository', () => {
    const [first] = testReplay.services;
    if (!first) throw new Error('the test replay has services');
    const repo = {
      ...first,
      id: 'shop/checkout',
      name: 'shop/checkout',
      resource: 'shop/checkout',
    };
    const replay = { ...testReplay, services: [...testReplay.services, repo] };
    const merge = change({ id: 'merge', source: 'gitlab', target: { name: 'shop/checkout' } });
    const rollout = change({
      id: 'rollout',
      service: 'checkout',
      target: { cluster: 'prod', name: 'checkout' },
    });
    const failed = change({ id: 'failed', source: 'gitlab', target: { name: 'shop/checkout' } });
    expect(nodeForSet(replay, [merge, rollout, failed])?.id).toBe('checkout');
    expect(nodeForSet(replay, [merge])?.id).toBe('shop/checkout');
  });
});

describe('diffLines', () => {
  it('shows old and new values', () => {
    expect(
      diffLines([
        { op: 'test', path: '/spec/replicas', value: 3 },
        { op: 'replace', path: '/spec/replicas', value: 5 },
        { op: 'remove', path: '/ingress/tcp-5432' },
        { op: 'add', path: '/data/cache_ttl', value: '120s' },
      ]),
    ).toEqual([
      { sign: '-', text: 'spec.replicas: 3' },
      { sign: '+', text: 'spec.replicas: 5' },
      { sign: '-', text: 'ingress.tcp-5432' },
      { sign: '+', text: 'data.cache_ttl: 120s' },
    ]);
    expect(diffLines(undefined)).toEqual([]);
  });
});

describe('replayFromChanges', () => {
  const now = ms('2026-12-30T04:00:00Z');
  const replay = replayFromChanges(
    [
      change({ id: 'a', service: 'payments', occurred_at: '2026-12-30T03:10:00Z' }),
      change({ id: 'b', service: 'payments', occurred_at: '2026-12-30T03:20:00Z' }),
      change({ id: 'c', target: { name: 'search-config' }, occurred_at: '2026-12-30T03:30:00Z' }),
      change({
        id: 'd',
        source: 'cloudtrail',
        service: 'orders-db',
        target: { name: 'orders-db-sg' },
        occurred_at: '2026-12-30T03:40:00Z',
      }),
    ],
    now,
  );

  it('covers the last 2 hours with no health, alerts or links', () => {
    expect(replay.start).toBe('2026-12-30T02:00:00.000Z');
    expect(replay.end).toBe('2026-12-30T04:00:00.000Z');
    expect([replay.health, replay.alerts, replay.links]).toEqual([[], [], []]);
  });

  it('says where each node lives, from its changes and the agents', () => {
    const placed = replayFromChanges(
      [
        change({
          id: 'a',
          service: 'payments',
          target: { name: 'payments', cluster: 'prod-eu-1', namespace: 'shop' },
        }),
        change({
          id: 'b',
          source: 'cloudtrail',
          target: { name: 'orders-db-sg', aws_account: '111122223333', region: 'eu-west-1' },
        }),
      ],
      now,
      {
        spans: [],
        workloads: [
          {
            cluster: 'prod-us-1',
            namespace: 'shop',
            workload_kind: 'Deployment',
            workload: 'search',
            service: 'search',
            status: 'healthy',
            text: '2 of 2 ready',
            since: '2026-12-30T03:00:00Z',
          },
        ],
      },
    );
    const where = (id: string) => {
      const s = placed.services.find((n) => n.id === id);
      return [s?.cluster, s?.account, s?.region];
    };
    expect(where('payments')).toEqual(['prod-eu-1', undefined, undefined]);
    expect(where('orders-db-sg')).toEqual([undefined, '111122223333', 'eu-west-1']);
    expect(where('search')).toEqual(['prod-us-1', undefined, undefined]);
  });

  it('draws one node per service, or per target without one', () => {
    expect(replay.services.map((s) => [s.id, s.column, s.row, s.healthy])).toEqual([
      ['payments', 2, 0, '2 changes'],
      ['search-config', 1, 0, '1 change'],
      ['orders-db', 0, 0, '1 change'],
    ]);
    const searchChange = change({ id: 'e', target: { name: 'search-config' } });
    expect(nodeFor(replay, searchChange)?.id).toBe('search-config');
  });
});

describe('replayFromChanges with workload health', () => {
  const now = ms('2026-12-30T04:00:00Z');
  const workload = {
    cluster: 'prod',
    namespace: 'shop',
    workload_kind: 'Deployment',
  };
  const replay = replayFromChanges(
    [change({ id: 'a', service: 'checkout', occurred_at: '2026-12-30T03:10:00Z' })],
    now,
    {
      spans: [
        {
          ...workload,
          workload: 'checkout',
          service: 'checkout',
          status: 'failing',
          text: '0 of 3 ready: BackOff',
          from: '2026-12-30T03:12:00Z',
          to: '2026-12-30T03:30:00Z',
        },
        {
          ...workload,
          workload: 'orders',
          service: 'orders',
          status: 'affected',
          text: '1 of 2 ready',
          from: '2026-12-30T03:50:00Z',
        },
      ],
      workloads: [
        {
          ...workload,
          workload: 'checkout',
          service: 'checkout',
          status: 'healthy',
          text: '3 of 3 ready',
          since: '2026-12-30T03:30:00Z',
        },
        {
          ...workload,
          workload: 'orders',
          service: 'orders',
          status: 'affected',
          text: '1 of 2 ready',
          since: '2026-12-30T03:50:00Z',
        },
      ],
    },
  );

  it('adds a node for each workload, with the text of a healthy one now', () => {
    expect(replay.services.map((s) => [s.id, s.healthy])).toEqual([
      ['checkout', '3 of 3 ready · 1 change'],
      // Its trouble is told by its span, not by the times before it.
      ['orders', 'No problems reported'],
    ]);
  });

  it('colours a workload while it was unhealthy, up to now when still', () => {
    const [checkout, orders] = replay.services;
    if (!checkout || !orders) throw new Error('both nodes are drawn');
    expect(statusAt(replay, checkout, ms('2026-12-30T03:20:00Z'))).toEqual({
      status: 'failing',
      text: '0 of 3 ready: BackOff',
    });
    expect(statusAt(replay, checkout, ms('2026-12-30T03:31:00Z')).status).toBe('healthy');
    expect(statusAt(replay, orders, ms('2026-12-30T03:59:59Z')).status).toBe('affected');
    expect(statusAt(replay, orders, ms(replay.end)).status).toBe('affected');
  });
});

describe('replayFromChanges with links from the services file', () => {
  const replay = replayFromChanges(
    [change({ id: 'a', service: 'checkout', occurred_at: '2026-12-30T03:00:00Z' })],
    ms('2026-12-30T04:00:00Z'),
    undefined,
    [
      { from: 'checkout', to: 'orders' },
      { from: 'orders', to: 'orders-db' },
    ],
  );

  it('joins the nodes and adds the ones only the file names', () => {
    // Upstream first, the way a failure spreads.
    expect(replay.links).toEqual([
      ['orders', 'checkout'],
      ['orders-db', 'orders'],
    ]);
    expect(replay.services.map((s) => [s.id, s.kind, s.healthy])).toEqual([
      ['checkout', 'Kubernetes', '1 change'],
      ['orders', 'Named in the services file', 'Nothing recorded'],
      ['orders-db', 'Named in the services file', 'Nothing recorded'],
    ]);
  });

  it('reads left to right, from what is depended on to what depends on it', () => {
    expect(replay.services.map((s) => [s.id, s.column, s.row])).toEqual([
      ['checkout', 3, 0],
      ['orders', 2, 0],
      ['orders-db', 1, 0],
    ]);
  });
});

describe('replayFromChanges grouped by app', () => {
  const healthy = (service: string, namespace: string, project?: string) => ({
    cluster: 'prod',
    namespace,
    workload_kind: 'Deployment',
    workload: service,
    service,
    ...(project === undefined ? {} : { project }),
    status: 'healthy' as const,
    text: 'ready',
    since: '2026-12-30T03:00:00Z',
  });
  const replay = replayFromChanges(
    [
      change({ id: 'a', source: 'cloudtrail', target: { name: 'orders-db-sg' } }),
      change({ id: 'b', source: 'cloudtrail', target: { name: 'audit-bucket' } }),
      change({ id: 'c', target: { name: 'cache', namespace: 'infra' } }),
    ],
    ms('2026-12-30T04:00:00Z'),
    {
      spans: [],
      workloads: [
        healthy('checkout', 'shop', 'store'),
        healthy('web', 'shop', 'store'),
        healthy('reports', 'shop', 'store'),
        healthy('billing', 'finance'),
      ],
    },
    [
      { from: 'checkout', to: 'orders-db' },
      { from: 'orders-db', to: 'orders-db-sg' },
      { from: 'web', to: 'checkout' },
      { from: 'reports', to: 'audit-bucket' },
      { from: 'billing', to: 'audit-bucket' },
    ],
    [],
    { reports: 'reporting' },
  );
  const app = (id: string) => replay.services.find((s) => s.id === id)?.project;

  it('takes the services file over the part-of label over the namespace', () => {
    expect(app('reports')).toBe('reporting');
    expect(app('checkout')).toBe('store');
    expect(app('billing')).toBe('finance');
    expect(app('cache')).toBe('infra');
  });

  it('puts a resource in the app of what depends on it, down a chain', () => {
    expect(app('orders-db')).toBe('store');
    expect(app('orders-db-sg')).toBe('store');
  });

  it('puts a resource two apps depend on in the shared group', () => {
    expect(app('audit-bucket')).toBe('Shared');
  });

  it('shares columns across apps and counts rows within each', () => {
    const at = (id: string) => {
      const s = replay.services.find((n) => n.id === id);
      return s && [s.column, s.row];
    };
    expect(at('orders-db-sg')).toEqual([0, 0]);
    expect(at('orders-db')).toEqual([1, 0]);
    expect(at('checkout')).toEqual([2, 0]);
    expect(at('web')).toEqual([3, 0]);
    expect(at('billing')?.[1]).toBe(0);
    expect(at('reports')?.[1]).toBe(0);
  });

  it('groups nothing when no node names an app', () => {
    const plain = replayFromChanges(
      [change({ id: 'a', service: 'checkout' })],
      ms('2026-12-30T04:00:00Z'),
    );
    expect(plain.services.map((s) => s.project)).toEqual([undefined]);
  });
});

describe('layOutByProject', () => {
  it('puts every caller left of what it calls, across apps too', () => {
    const flow: [string, string][] = [
      ['orders-db', 'payments'],
      ['payments', 'checkout'],
      ['checkout', 'web'],
    ];
    const project = new Map([
      ['orders-db', 'payments'],
      ['payments', 'payments'],
      ['checkout', 'store'],
      ['web', 'store'],
    ]);
    const place = layOutByProject([...project.keys()], new Set(), flow, project);
    for (const [dependency, caller] of flow)
      expect(place.get(caller)?.column).toBeGreaterThan(place.get(dependency)?.column ?? Infinity);
    // Rows count within each app's box.
    expect(place.get('payments')?.row).toBe(0);
    expect(place.get('checkout')?.row).toBe(0);
  });
});

describe('layOutByProject with repositories', () => {
  it('starts every row with its repository, level with what it deploys', () => {
    const flow: [string, string][] = [
      ['checkout', 'web'],
      ['search', 'web'],
      ['web', 'shop/storefront'],
      ['search', 'acme/search'],
    ];
    const ids = ['web', 'checkout', 'search', 'shop/storefront', 'acme/search'];
    const place = layOutByProject(
      ids,
      new Set(),
      flow,
      new Map(ids.map((id) => [id, 'store'])),
      new Set(['shop/storefront', 'acme/search']),
    );
    const first = Math.max(...[...place.values()].map((p) => p.column));
    expect(place.get('shop/storefront')?.column).toBe(first);
    expect(place.get('acme/search')?.column).toBe(first);
    expect(place.get('web')?.row).toBe(place.get('shop/storefront')?.row);
    expect(place.get('search')?.row).toBe(place.get('acme/search')?.row);
  });
});

describe('withOwners', () => {
  it('gives a change the service its resource belongs to, when its source names none', () => {
    const [aws, named] = withOwners(
      [
        change({ id: 'a', source: 'cloudtrail', target: { name: 'sg-1' } }),
        change({ id: 'b', service: 'web', target: { name: 'sg-1' } }),
      ],
      { 'sg-1': 'orders-db-sg' },
    );
    expect(aws?.service).toBe('orders-db-sg');
    expect(named?.service).toBe('web');
  });
});

describe('failureOrder', () => {
  const span = (service: string, from: string, to: string) => ({
    service,
    from: `2026-12-30T02:${from}:00Z`,
    to: `2026-12-30T02:${to}:00Z`,
    status: 'failing' as const,
    text: 'down',
  });
  const replay = {
    ...testReplay,
    health: [
      span('web', '12', '20'),
      span('payments', '05', '08'),
      // Back to back with the one before, so payments counts from 02:05.
      span('payments', '08', '20'),
      span('checkout', '10', '20'),
      span('search', '01', '03'),
    ],
  };

  it('lists what is unhealthy now, first to go unhealthy first', () => {
    expect(failureOrder(replay, ms('2026-12-30T02:15:00Z'))).toEqual([
      'payments',
      'checkout',
      'web',
    ]);
  });
});

describe('deploysOf and repositories on the map', () => {
  const changes = [
    change({ id: 'm', change_set_id: 's', source: 'gitlab', target: { name: 'shop/payments' } }),
    change({
      id: 'r',
      change_set_id: 's',
      service: 'payments',
      target: { name: 'payments', namespace: 'payments', cluster: 'prod' },
    }),
    change({ id: 'o', source: 'gitlab', target: { name: 'shop/docs' } }),
  ];

  it('joins a repository to what its merge rolled out to', () => {
    expect(deploysOf(changes)).toEqual([['shop/payments', 'payments']]);
  });

  it('puts the repository in that app, left of it, and one that deploys nothing in the first column too', () => {
    const replay = replayFromChanges(changes, ms('2026-12-30T03:00:00Z'));
    const node = (id: string) => replay.services.find((s) => s.id === id);
    expect(node('shop/payments')?.project).toBe('payments');
    // Higher columns are drawn further left.
    expect(node('shop/payments')?.column).toBeGreaterThan(node('payments')?.column ?? Infinity);
    expect(node('shop/docs')?.column).toBe(node('shop/payments')?.column);
    expect(replay.deploys).toEqual([['shop/payments', 'payments']]);
  });
});

describe('nodeName', () => {
  it('names a Helm release Secret after its release', () => {
    expect(
      nodeName(
        change({ id: 'h', source: 'helm', target: { name: 'sh.helm.release.v1.mailer.v3' } }),
      ),
    ).toBe('mailer');
  });
});

describe('groupedByProject', () => {
  it('leaves a demo without apps as it was placed', () => {
    expect(groupedByProject(testReplay)).toBe(testReplay);
  });

  it('lays a demo out again app by app when it names them', () => {
    const named = {
      ...testReplay,
      services: testReplay.services.map((s) =>
        s.column === 0 ? s : { ...s, project: s.id === 'reports' ? 'reporting' : 'store' },
      ),
    };
    const grouped = groupedByProject(named);
    const sg = grouped.services.find((s) => s.id === 'orders-db-sg');
    expect(sg?.project).toBe('store');
    expect(grouped.services.every((s) => s.project !== undefined)).toBe(true);
  });

  it('puts a repository in the demo first, in the app of what it deploys', () => {
    const named = {
      ...testReplay,
      services: [
        {
          id: 'shop/payments',
          name: 'shop/payments',
          kind: 'GitLab',
          column: 0,
          row: 0,
          resource: 'shop/payments',
          healthy: 'Merged checkout 2.1',
        },
        ...testReplay.services.map((s) => (s.column === 0 ? s : { ...s, project: 'store' })),
      ],
      deploys: [['shop/payments', 'checkout']] as [string, string][],
    };
    const grouped = groupedByProject(named);
    const repo = grouped.services.find((s) => s.id === 'shop/payments');
    expect(repo?.project).toBe('store');
    const others = grouped.services.filter((s) => s.id !== 'shop/payments');
    expect(others.every((s) => s.column < (repo?.column ?? 0))).toBe(true);
  });
});

describe('layOut', () => {
  const at = (place: ReturnType<typeof layOut>) =>
    Object.fromEntries([...place].map(([id, p]) => [id, [p.column, p.row]]));

  it('puts a node right of the deepest node it depends on', () => {
    const place = layOut(['sg', 'db', 'orders', 'checkout', 'web'], new Set(['sg']), [
      ['sg', 'db'],
      ['db', 'orders'],
      ['db', 'checkout'],
      ['orders', 'checkout'],
    ]);
    expect(at(place)).toEqual({
      sg: [0, 0],
      db: [1, 0],
      orders: [2, 0],
      checkout: [3, 0],
      // Unlinked nodes fill in below, across the columns inside, from the
      // highest, which the map draws on the left.
      web: [3, 1],
    });
  });

  it('puts a node that depends on nothing just left of what depends on it', () => {
    const place = layOut(['db', 'orders', 'payments', 'checkout'], new Set(), [
      ['db', 'orders'],
      ['orders', 'checkout'],
      ['payments', 'checkout'],
    ]);
    expect(at(place)).toEqual({
      db: [1, 0],
      orders: [2, 0],
      payments: [2, 1],
      checkout: [3, 0],
    });
  });

  it('survives a cycle in the services file', () => {
    const place = layOut(['a', 'b'], new Set(), [
      ['a', 'b'],
      ['b', 'a'],
    ]);
    expect(place.size).toBe(2);
  });

  it('orders a column by where its upstream sits, so lines cross less', () => {
    const place = layOut(['x', 'y', 'from-y', 'from-x'], new Set(), [
      ['x', 'from-x'],
      ['y', 'from-y'],
    ]);
    expect(at(place)).toEqual({ x: [1, 0], y: [1, 1], 'from-x': [2, 0], 'from-y': [2, 1] });
  });
});

describe('replayFromChanges with alerts', () => {
  const replay = replayFromChanges(
    [change({ id: 'a', service: 'checkout', occurred_at: '2026-12-30T03:00:00Z' })],
    ms('2026-12-30T04:00:00Z'),
    undefined,
    [],
    [
      {
        id: 1,
        name: 'Later',
        summary: 'Checkout errors above 5%',
        service: 'checkout',
        started_at: '2026-12-30T03:40:00Z',
      },
      {
        id: 2,
        name: 'OrdersDown',
        summary: 'Orders is down',
        service: 'orders',
        started_at: '2026-12-30T03:10:00Z',
        ended_at: '2026-12-30T03:30:00Z',
      },
      { id: 3, name: 'Nowhere', summary: 'No service named', started_at: '2026-12-30T03:05:00Z' },
    ],
  );

  it('keeps alerts that name a service, oldest first, titled by their summary', () => {
    expect(replay.alerts).toEqual([
      {
        id: 2,
        service: 'orders',
        title: 'Orders is down',
        fired_at: '2026-12-30T03:10:00Z',
        resolved_at: '2026-12-30T03:30:00Z',
      },
      {
        id: 1,
        service: 'checkout',
        title: 'Checkout errors above 5%',
        fired_at: '2026-12-30T03:40:00Z',
      },
    ]);
  });

  it('adds a node for a service only an alert names', () => {
    expect(replay.services.map((s) => [s.id, s.kind])).toEqual([
      ['checkout', 'Kubernetes'],
      ['orders', 'Named in an alert'],
    ]);
  });

  it('finds the alert firing at a moment', () => {
    expect(alertAt(replay, ms('2026-12-30T03:20:00Z'))?.service).toBe('orders');
    expect(alertAt(replay, ms('2026-12-30T03:35:00Z'))).toBeUndefined();
  });

  it('picks the alert that fired last when several are firing', () => {
    const both = replayFromChanges(
      [],
      ms('2026-12-30T04:00:00Z'),
      undefined,
      [],
      [
        {
          id: 1,
          name: 'Old',
          summary: 'Old and never resolved',
          service: 'a',
          started_at: '2026-12-30T03:00:00Z',
        },
        {
          id: 2,
          name: 'New',
          summary: 'Just fired',
          service: 'b',
          started_at: '2026-12-30T03:50:00Z',
        },
      ],
    );
    expect(alertAt(both, ms('2026-12-30T03:55:00Z'))?.id).toBe(2);
    expect(alertAt(both, ms('2026-12-30T03:10:00Z'))?.id).toBe(1);
  });
});

describe('windowFor', () => {
  const now = Date.parse('2027-01-02T12:00:00Z');
  const hours = (n: number) => n * 60 * 60 * 1000;

  it('is the last 2 hours without a moment, or for one inside them', () => {
    const live = { from: now - hours(2), to: now };
    expect(windowFor(undefined, now)).toEqual(live);
    expect(windowFor(now - hours(1), now)).toEqual(live);
  });

  it('centres 2 hours on an older moment', () => {
    const at = Date.parse('2026-12-28T09:30:00Z');
    expect(windowFor(at, now)).toEqual({ from: at - hours(1), to: at + hours(1) });
  });
});

describe('areaOf', () => {
  it('puts AWS and Terraform in the cloud, repositories with the code, workloads in the cluster', () => {
    expect(areaOf('AWS RDS database')).toBe('cloud');
    expect(areaOf('AWS')).toBe('cloud');
    expect(areaOf('Terraform')).toBe('cloud');
    expect(areaOf('GitLab')).toBe('code');
    expect(areaOf('GitHub')).toBe('code');
    expect(areaOf('Deployment in shop')).toBe('cluster');
    expect(areaOf('Helm')).toBe('cluster');
    expect(areaOf('Argo CD')).toBe('cluster');
    expect(areaOf('Kubernetes')).toBe('cluster');
    // Named only in an alert or the services file, it could be anywhere.
    expect(areaOf('Named in an alert')).toBeUndefined();
    expect(areaOf('Named in the services file')).toBeUndefined();
    // A word that merely contains the letters is not AWS.
    expect(areaOf('Deployment in laws')).toBe('cluster');
  });
});

describe('areasOf', () => {
  // Columns 200 apart, rows 100 apart, cards 150 wide.
  const geometry: Geometry = { cardW: 150, x: (s) => s.column * 200, y: (s) => s.row * 100 };
  const node = (id: string, kind: string, column: number, row = 0) => ({
    id,
    name: id,
    kind,
    column,
    row,
    healthy: '',
  });

  it('draws an area for each kind of place, left to right', () => {
    const areas = areasOf(
      [node('web', 'Deployment in shop', 0), node('db', 'AWS RDS database', 1)],
      geometry,
    );
    expect(areas.map((a) => a.name)).toEqual(['Kubernetes', 'AWS']);
  });

  it('draws none round a card that could live anywhere', () => {
    const areas = areasOf(
      [
        node('web', 'Deployment in shop', 0),
        node('api', 'Deployment in shop', 0, 2),
        // Between the two workloads, named only in an alert.
        node('ledger', 'Named in an alert', 0, 1),
        node('db', 'AWS RDS database', 1),
      ],
      geometry,
    );
    expect(areas).toEqual([]);
  });
});

describe('placeMarkers', () => {
  const change = (x: number, width = 40, folds = true) => ({
    x,
    width,
    folds,
    hosts: true,
    kind: 'change',
  });
  const alert = (x: number) => ({ x, width: 46, folds: true, hosts: true, kind: 'alert' });
  // No two markers in a row may cover each other, counts included.
  const apart = (placed: ReturnType<typeof placeMarkers>) => {
    for (const a of placed) {
      for (const b of placed) {
        if (a === b || a.row !== b.row) continue;
        const [l, r] = a.x < b.x ? [a, b] : [b, a];
        const half = (m: typeof a) => (m.width + foldedWidth(m.more.length)) / 2;
        expect(l.x + half(l)).toBeLessThan(r.x - half(r));
      }
    }
  };

  it('puts markers that clear each other in one row', () => {
    const placed = placeMarkers([change(0), change(100), alert(200)], 2);
    expect(placed.map((m) => m.row)).toEqual([0, 0, 0]);
  });

  it('folds crowded changes into the marker they would cover, counting them', () => {
    const placed = placeMarkers([change(0), change(10), change(20), change(30)], 2);
    expect(placed).toHaveLength(2);
    expect(placed[1]?.more).toHaveLength(2);
    apart(placed);
  });

  it('opens a row for a likely cause rather than cover another', () => {
    const placed = placeMarkers([change(0), change(10), change(20, 50, false)], 2);
    expect(placed.map((m) => m.row)).toEqual([0, 1, 2]);
    apart(placed);
  });

  it('folds an alert only into another alert', () => {
    const placed = placeMarkers([change(0), change(10), alert(20), alert(30)], 2);
    expect(placed.map((m) => [m.kind, m.row, m.more.length])).toEqual([
      ['change', 0, 0],
      ['change', 1, 0],
      ['alert', 2, 1],
    ]);
    apart(placed);
  });

  it('keeps a grown host clear of the next marker in its row', () => {
    // Many changes fold into the first, whose count makes it wider; a later
    // marker that would touch it goes to another row.
    const crowd = [0, 2, 4, 6, 8, 10].map((x) => change(x));
    const placed = placeMarkers([...crowd, change(70), change(90)], 2);
    apart(placed);
  });
});

describe('worthShowing', () => {
  const extra = {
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
      {
        id: 'shop/api',
        name: 'shop/api',
        kind: 'GitHub repository',
        column: 3,
        row: 0,
        healthy: '',
      },
    ],
    links: [...testReplay.links, ['checkout', 'search'] as [string, string]],
    deploys: [['shop/api', 'checkout'] as [string, string]],
  };

  it('keeps what went wrong, its neighbours and what deployed to it', () => {
    expect([...worthShowing(extra)].sort()).toEqual([
      'checkout',
      'orders-db',
      'orders-db-sg',
      'search',
      'shop/api',
    ]);
  });

  it('counts only trouble around a moment, when given one', () => {
    // checkout failed from 02:15; orders-db-sg from 02:11.
    const around = {
      from: Date.parse('2026-12-30T02:12:00Z'),
      to: Date.parse('2026-12-30T02:13:00Z'),
    };
    expect([...worthShowing(extra, around)].sort()).toEqual(['orders-db', 'orders-db-sg']);
  });

  it('is empty when nothing went wrong', () => {
    expect(worthShowing({ ...extra, health: [], alerts: [] }).size).toBe(0);
  });
});
