import { describe, expect, it } from 'vitest';
import {
  type SourceRow,
  describeExtraPermissions,
  describeNamesWho,
  formatWhen,
  sourceTitle,
} from './sources.ts';

const row = (fields: Partial<SourceRow>): SourceRow => ({
  source: 'kubernetes',
  names_who: true,
  how: 'Audit log webhook',
  last_event: null,
  offline: false,
  retention_days: 90,
  ...fields,
});

describe('sources', () => {
  it('titles rows by source and name', () => {
    expect(sourceTitle(row({ name: 'prod' }))).toBe('Kubernetes prod');
    expect(sourceTitle(row({ source: 'cloudtrail', name: '111122223333' }))).toBe(
      'AWS account 111122223333',
    );
    expect(sourceTitle(row({ source: 'cloudtrail' }))).toBe('AWS CloudTrail');
    expect(sourceTitle(row({ source: 'gitlab' }))).toBe('GitLab');
  });

  it('says whether a source names who in words', () => {
    expect(describeNamesWho(row({ names_who: true }))).toBe('Yes');
    expect(describeNamesWho(row({ names_who: false }))).toBe('No');
    expect(describeNamesWho(row({ names_who: null }))).toBe('Not reported');
    expect(describeNamesWho(row({ source: 'terraform', names_who: null }))).toBe('Sometimes');
  });

  it('names what an agent can do beyond reading', () => {
    expect(describeExtraPermissions(row({}))).toBeNull();
    expect(describeExtraPermissions(row({ extra_permissions: [] }))).toBeNull();
    expect(
      describeExtraPermissions(
        row({ extra_permissions: ['patch deployments.apps', 'get secrets'] }),
      ),
    ).toBe(
      'Agent can also patch deployments.apps, get secrets. It only needs to read; remove these from its service account.',
    );
    const wide = [
      ...['create', 'update', 'patch', 'delete', 'deletecollection'].flatMap((verb) => [
        `${verb} deployments.apps`,
        `${verb} configmaps`,
      ]),
      'get secrets',
      'list secrets',
      'watch secrets',
      'patch nodes',
    ];
    expect(describeExtraPermissions(row({ extra_permissions: wide }))).toBe(
      'Agent can also write deployments.apps, configmaps; read secrets; patch nodes. It only needs to read; remove these from its service account.',
    );
  });

  it('keeps namespaces, counts and incomplete checks in what it names', () => {
    expect(
      describeExtraPermissions(
        row({
          extra_permissions: [
            'patch nodes',
            'read secrets in ledger',
            'write deployments in shop',
            'and 3 more',
          ],
        }),
      ),
    ).toBe(
      'Agent can also patch nodes; read secrets in ledger, write deployments in shop, and 3 more. It only needs to read; remove these from its service account.',
    );
    expect(
      describeExtraPermissions(
        row({ extra_permissions: ['read secrets in ledger', 'could not check every namespace'] }),
      ),
    ).toBe(
      "Agent can also read secrets in ledger. It only needs to read; remove these from its service account. Agent couldn't check its access in every namespace; see its log.",
    );
    expect(
      describeExtraPermissions(row({ extra_permissions: ['could not check every namespace'] })),
    ).toBe("Agent couldn't check its access in every namespace; see its log.");
  });

  it('adds the date to times before today', () => {
    const now = new Date(2026, 11, 30, 12, 0);
    expect(formatWhen(new Date(2026, 11, 30, 9, 5).toISOString(), now)).toBe('09:05');
    expect(formatWhen(new Date(2026, 11, 28, 9, 5).toISOString(), now)).toMatch(/28.*09:05/);
  });
});
