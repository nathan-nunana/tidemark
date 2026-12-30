import { describe, expect, it } from 'vitest';
import { alertAt, diffLines, ms, nodeFor, statusAt } from './replay.ts';
import { change } from './test-changes.ts';
import { testReplay } from './test-replay.ts';

const sg = testReplay.services[0];
if (!sg) throw new Error('the test replay has a security group');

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
