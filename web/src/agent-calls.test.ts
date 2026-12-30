import { describe, expect, it } from 'vitest';
import {
  type AgentCall,
  type AgentRead,
  answerLines,
  describeAnswer,
  describeQuestion,
} from './agent-calls.ts';

const read = (fields: Partial<AgentRead>): AgentRead => ({
  at: '2026-12-30T11:05:00Z',
  path: '/v1/changes',
  status: 200,
  answer: { changes: [] },
  answer_bytes: 14,
  ...fields,
});

const call = (tool: string | undefined, reads: AgentRead[]): AgentCall => ({
  at: '2026-12-30T11:05:00Z',
  agent: 'holmes',
  ...(tool === undefined ? {} : { tool }),
  reads,
});

const causes = {
  alert: { id: 7, name: 'CheckoutErrors' },
  causes: [
    {
      change_set_id: 'set-1',
      score: 94,
      changes: [
        {
          id: 'a',
          summary: 'ConfigMap shop/checkout: PAYMENT_TIMEOUT_MS changed',
          actor: 'unknown',
        },
        { id: 'b', summary: 'Deployment shop/checkout restarted', actor: 'unknown' },
      ],
      reasons: [
        { rule: 'same_service', points: 50, text: 'Changed checkout, the service that alerted' },
        { rule: 'config', points: 15, text: 'A config change' },
      ],
    },
  ],
};

describe('agent calls', () => {
  it('puts each tool call as the question the agent asked', () => {
    expect(
      describeQuestion(
        call('list_changes', [read({ path: '/v1/changes?since=6h&namespace=shop&limit=50' })]),
      ),
    ).toBe('What changed in namespace shop in the last 6h?');
    expect(describeQuestion(call('list_changes', [read({ path: '/v1/changes?limit=50' })]))).toBe(
      'What changed in the last 2h?',
    );
    expect(describeQuestion(call('get_change', [read({ path: '/v1/changes/01ABC' })]))).toBe(
      'What is change 01ABC?',
    );
    expect(
      describeQuestion(
        call('changes_before_alert', [
          read({ path: '/v1/alerts?since=24h' }),
          read({ path: '/v1/alerts/7/causes', answer: causes }),
        ]),
      ),
    ).toBe('What changed before CheckoutErrors?');
    expect(
      describeQuestion(call('changes_before_alert', [read({ path: '/v1/alerts?since=24h' })])),
    ).toBe('Which alerts fired in the last day?');
    expect(
      describeQuestion(
        call('changes_before_alert', [
          read({ path: '/v1/alerts/99/causes', status: 404, answer: { error: 'no alert' } }),
        ]),
      ),
    ).toBe('What changed before alert 99?');
    expect(
      describeQuestion(call('who_changed', [read({ path: '/v1/changes?resource=orders' })])),
    ).toBe('Who changed orders?');
    expect(describeQuestion(call(undefined, [read({ path: '/v1/audit' })]))).toBe('Read /v1/audit');
  });

  it('says what each read answered in words', () => {
    expect(describeAnswer(read({ answer: causes }))).toBe('1 likely cause');
    expect(describeAnswer(read({ answer: { causes: [] } }))).toBe('No changes before it');
    expect(describeAnswer(read({ answer: { changes: [{}, {}] } }))).toBe('2 changes');
    expect(describeAnswer(read({ answer: { alerts: [{}] } }))).toBe('1 alert');
    expect(
      describeAnswer(
        read({ status: 403, answer: { error: 'only admins can read the audit log' } }),
      ),
    ).toBe('Refused with 403: only admins can read the audit log');
    expect(describeAnswer(read({ answer: null, answer_bytes: 300_000 }))).toBe(
      '293 KB, too large to keep',
    );
  });

  it('lists causes with their points and reasons', () => {
    expect(answerLines(read({ answer: causes }))).toEqual([
      {
        key: 'set-1',
        lead: '94 points',
        text: 'ConfigMap shop/checkout: PAYMENT_TIMEOUT_MS changed and 1 more change',
        detail: 'Changed checkout, the service that alerted. A config change',
      },
    ]);
    const [line] = answerLines(
      read({ answer: { changes: [{ id: 'x', summary: 'Scaled orders', actor: 'ama' }] } }),
    );
    expect(line).toMatchObject({ key: 'x', text: 'Scaled orders', detail: 'By ama', lead: '' });
    expect(answerLines(read({ status: 404, answer: { error: 'gone' } }))).toEqual([]);
  });
});
