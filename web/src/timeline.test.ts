import { describe, expect, it } from 'vitest';
import type { Cause } from './replay.ts';
import { change } from './test-changes.ts';
import { testReplay } from './test-replay.ts';
import {
  alertLines,
  columnsOf,
  foldedCount,
  gapsIn,
  logOf,
  offset,
  plain,
  postmortemOf,
  rowsOf,
  samePick,
  stack,
  timelineSpan,
  troubleAfter,
} from './timeline.ts';

const at = (hhmm: string) => Date.parse(`2026-12-30T${hhmm}Z`);
const [alert] = testReplay.alerts;
if (alert === undefined) throw new Error('the test replay has an alert');

const sg = change({
  id: 'sg',
  source: 'cloudtrail',
  occurred_at: '2026-12-30T02:10:30Z',
  summary: 'Revoke tcp 5432 on orders-db-sg',
  service: 'orders-db-sg',
  actor: 'platform-admin',
});
const early = change({ id: 'early', occurred_at: '2026-12-30T01:50:00Z' });

function cause(id: string, occurred: string, score: number): Cause {
  return {
    change_set_id: id,
    score,
    late: false,
    reasons: [],
    changes: [change({ id, occurred_at: occurred, service: 'orders-db-sg' })],
  };
}

describe('timelineSpan', () => {
  it('starts 15 minutes before the alert and ends 5 minutes after it resolved', () => {
    const span = timelineSpan(testReplay, alert, []);
    expect(span).toEqual({ from: at('02:01:00'), to: at('02:30:00') });
  });

  it('starts at an earlier top cause, but never before the replay', () => {
    expect(timelineSpan(testReplay, alert, [cause('sg', '2026-12-30T01:58:00Z', 50)]).from).toBe(
      at('02:00:00'),
    );
    expect(timelineSpan(testReplay, alert, [cause('sg', '2026-12-30T02:00:30Z', 50)]).from).toBe(
      at('02:00:00'),
    );
  });
});

describe('offset', () => {
  it('counts from the alert', () => {
    expect(offset(at('02:16:00'), at('02:16:00'))).toBe('T0');
    expect(offset(at('02:12:12'), at('02:16:00'))).toBe('T−3m48s');
    expect(offset(at('02:18:00'), at('02:16:00'))).toBe('T+2m');
    expect(offset(at('02:15:20'), at('02:16:00'))).toBe('T−40s');
  });
});

describe('rowsOf', () => {
  it('lists change sets in the span oldest first, ranking the top causes', () => {
    const late = change({ id: 'late', occurred_at: '2026-12-30T02:14:00Z' });
    const rows = rowsOf([late, sg, early], [cause('sg', sg.occurred_at, 60)], {
      from: at('02:01:00'),
      to: at('02:30:00'),
    });
    expect(rows.map((r) => [r.id, r.rank])).toEqual([
      ['sg', 1],
      ['late', undefined],
    ]);
    expect(rows[0]).toMatchObject({ title: 'Revoke tcp 5432 on orders-db-sg', sources: 'AWS' });
    // A named person with no pipeline behind the change made it outside CI.
    expect(rows[0]?.tags.map((t) => t.text)).toEqual(['Made outside CI']);
  });

  it('counts the change sets folded away before the span', () => {
    expect(foldedCount([sg, early], { from: at('02:01:00'), to: at('02:30:00') })).toBe(1);
  });
});

describe('stack', () => {
  it('keeps rows at their time unless they would overlap the one before', () => {
    expect(stack([10, 20, 100, 105], 24)).toEqual([10, 34, 100, 124]);
  });
});

describe('columnsOf', () => {
  it('gives each unhealthy service a column in the order it failed, with healthy stretches between', () => {
    const columns = columnsOf(testReplay, { from: at('02:01:00'), to: at('02:30:00') });
    expect(columns.map((c) => c.name)).toEqual(['orders-db-sg', 'checkout']);
    // orders-db sits between them, so checkout says what it depends on.
    expect(columns.map((c) => c.dependsOn)).toEqual([[], ['orders-db']]);
    expect(columns[1]?.segments).toEqual([
      { from: at('02:01:00'), to: at('02:15:00'), status: 'healthy', text: '4 of 4 ready' },
      { from: at('02:15:00'), to: at('02:25:00'), status: 'failing', text: '1 of 4 ready' },
      { from: at('02:25:00'), to: at('02:30:00'), status: 'healthy', text: '4 of 4 ready' },
    ]);
  });

  it('leaves out services healthy the whole span', () => {
    expect(columnsOf(testReplay, { from: at('02:26:00'), to: at('02:30:00') })).toEqual([]);
  });
});

describe('alertLines and gaps', () => {
  it('marks the alert the timeline is for', () => {
    expect(alertLines(testReplay, alert, { from: at('02:01:00'), to: at('02:30:00') })).toEqual([
      { at: at('02:16:00'), label: 'Checkout is failing', current: true },
    ]);
  });

  it('clips agent gaps to the span and ends an open one now', () => {
    const gaps = gapsIn(
      [
        { cluster: 'prod', from: '2026-12-30T01:55:00Z', to: '2026-12-30T02:05:00Z' },
        { cluster: 'dev', from: '2026-12-30T02:20:00Z' },
      ],
      { from: at('02:01:00'), to: at('02:30:00') },
      at('02:22:00'),
    );
    expect(gaps).toEqual([
      { cluster: 'prod', from: at('02:01:00'), to: at('02:05:00') },
      { cluster: 'dev', from: at('02:20:00'), to: at('02:22:00') },
    ]);
  });
});

describe('logOf', () => {
  it('merges changes, health, alerts and agent returns in time order', () => {
    const lines = logOf(
      testReplay,
      [sg, early],
      [{ cluster: 'prod', from: '2026-12-30T02:02:00Z', to: '2026-12-30T02:05:00Z' }],
      { from: at('02:01:00'), to: at('02:30:00') },
    );
    expect(lines.map((l) => [l.kind, l.object])).toEqual([
      ['agent', 'prod'],
      ['change', 'orders-db-sg'],
      ['failing', 'orders-db-sg'],
      ['failing', 'checkout'],
      ['alert', 'checkout'],
      ['recovered', 'orders-db-sg'],
      ['recovered', 'checkout'],
      ['resolved', 'checkout'],
    ]);
    expect(lines[1]).toMatchObject({
      text: 'Revoke tcp 5432 on orders-db-sg',
      actor: 'platform-admin',
      pick: { kind: 'change', id: 'sg' },
      tags: [{ text: 'Made outside CI', tone: 'plain' }],
    });
    // A health line picks the stretch it starts, and a recovery the healthy one after.
    expect(lines[2]?.pick).toEqual({
      kind: 'health',
      service: 'orders-db-sg',
      from: at('02:11:00'),
    });
    expect(lines[5]?.pick).toMatchObject({ kind: 'health', service: 'orders-db-sg' });
    expect(lines[0]?.pick).toBeUndefined();
  });
});

describe('postmortemOf', () => {
  it('writes the alert, its causes and every event as Markdown in UTC', () => {
    const lines = logOf(testReplay, [sg], [], { from: at('02:01:00'), to: at('02:30:00') });
    const text = postmortemOf(
      alert,
      [{ ...cause('sg', sg.occurred_at, 60), changes: [sg] }],
      lines,
      'https://tidemark.example/?t=x',
    );
    expect(text).toContain('## Checkout is failing');
    expect(text).toContain('- Fired: 2026-12-30 02:16:00 UTC');
    expect(text).toContain('- Resolved: 2026-12-30 02:27:00 UTC (T+11m)');
    expect(text).toContain('a ranking, not a confirmed cause');
    expect(text).toContain(
      '  1. Revoke tcp 5432 on orders-db-sg, 60 points, by platform-admin, T−5m30s',
    );
    expect(text).toContain('- Replay: https://tidemark.example/?t=x');
    expect(text).toContain('| Time (UTC) | T | Source | Object | Event | Who | Labels |');
    expect(text).toContain(
      '| 02:10:30 | T−5m30s | AWS | orders-db-sg | Revoke tcp 5432 on orders-db-sg | platform-admin | Made outside CI |',
    );
    expect(text).toContain(
      '| 02:16:00 | T0 | Alert | checkout | fired: Checkout is failing |  |  |',
    );
  });

  it('escapes pipes and says when the alert still fires', () => {
    const firing = { ...alert, resolved_at: undefined };
    const piped = change({ id: 'p', occurred_at: '2026-12-30T02:12:00Z', summary: 'a | b' });
    const lines = logOf(testReplay, [piped], [], { from: at('02:01:00'), to: at('02:30:00') });
    const text = postmortemOf(firing, [], lines, 'x');
    expect(text).toContain('still firing when this was copied');
    const hostile = postmortemOf(
      { ...firing, title: 'Down\n![x](https://evil.example/p.png)' },
      [],
      [],
      'x',
    );
    expect(hostile).toContain('## Down \\!\\[x\\]\\(https\\://evil.example/p.png\\)');
    expect(text).toContain('a \\| b');
    expect(text).not.toContain('Likely causes');
  });
});

describe('plain', () => {
  it('keeps text from a source from adding Markdown to the postmortem', () => {
    expect(plain('![x](https://evil.example/t.png)')).toBe(
      '\\!\\[x\\]\\(https\\://evil.example/t.png\\)',
    );
    expect(plain('[click](http://evil.example)')).toBe('\\[click\\]\\(http\\://evil.example\\)');
    expect(plain('<img src=x onerror=alert(1)>')).toBe('\\<img src=x onerror=alert\\(1\\)\\>');
    expect(plain('fine\n## Heading\r\n| cell')).toBe('fine \\#\\# Heading \\| cell');
    expect(plain('a \\| b')).toBe('a \\\\\\| b');
    expect(plain('see www.evil.example')).toBe('see www\\.evil.example');
    expect(plain('&lt; `code` *bold* _it_ ~s~')).toBe(
      '\\&lt; \\`code\\` \\*bold\\* \\_it\\_ \\~s\\~',
    );
  });

  it('leaves ordinary summaries readable', () => {
    expect(plain('Revoke tcp 5432 on orders-db-sg')).toBe('Revoke tcp 5432 on orders-db-sg');
    expect(plain('cache_ttl 60s → 120s')).toBe('cache\\_ttl 60s → 120s');
  });
});

describe('samePick', () => {
  it('matches a change set by id and a health stretch by service and start', () => {
    expect(samePick({ kind: 'change', id: 'a' }, { kind: 'change', id: 'a' })).toBe(true);
    expect(samePick({ kind: 'change', id: 'a' }, { kind: 'change', id: 'b' })).toBe(false);
    const h = { kind: 'health', service: 's', from: 1 } as const;
    expect(samePick(h, { ...h })).toBe(true);
    expect(samePick(h, { ...h, from: 2 })).toBe(false);
    expect(samePick(h, undefined)).toBe(false);
  });
});

describe('troubleAfter', () => {
  it('says how soon the cause’s service went unhealthy', () => {
    expect(troubleAfter(cause('sg', '2026-12-30T02:10:30Z', 60).changes, testReplay)).toBe(30_000);
    expect(
      troubleAfter(cause('sg', '2026-12-30T02:12:00Z', 60).changes, testReplay),
    ).toBeUndefined();
  });
});
