import type { Replay } from './replay.ts';

/** A small replay from 02:00 to 02:30: a security group, the database behind it, and checkout. */
export const testReplay: Replay = {
  start: '2026-12-30T02:00:00Z',
  end: '2026-12-30T02:30:00Z',
  services: [
    {
      id: 'orders-db-sg',
      name: 'orders-db-sg',
      kind: 'AWS security group',
      column: 0,
      row: 1,
      resource: 'orders-db-sg',
      healthy: 'Port 5432 open',
    },
    {
      id: 'orders-db',
      name: 'orders-db',
      kind: 'AWS RDS database',
      column: 0,
      row: 2,
      service: 'orders-db',
      healthy: 'Healthy',
    },
    {
      id: 'checkout',
      name: 'checkout',
      kind: 'Deployment in shop',
      column: 1,
      row: 2,
      service: 'checkout',
      healthy: '4 of 4 ready',
    },
  ],
  links: [
    ['orders-db-sg', 'orders-db'],
    ['orders-db', 'checkout'],
  ],
  health: [
    {
      service: 'orders-db-sg',
      from: '2026-12-30T02:11:00Z',
      to: '2026-12-30T02:24:00Z',
      status: 'failing',
      text: 'Port 5432 closed',
    },
    {
      service: 'checkout',
      from: '2026-12-30T02:15:00Z',
      to: '2026-12-30T02:25:00Z',
      status: 'failing',
      text: '1 of 4 ready',
    },
  ],
  alerts: [
    {
      service: 'checkout',
      title: 'Checkout is failing',
      fired_at: '2026-12-30T02:16:00Z',
      resolved_at: '2026-12-30T02:27:00Z',
    },
  ],
};
