import { describe, expect, it } from 'vitest';
import { type SourceRow, describeNamesWho, formatWhen, sourceTitle } from './sources.ts';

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
  });

  it('adds the date to times before today', () => {
    const now = new Date(2026, 11, 30, 12, 0);
    expect(formatWhen(new Date(2026, 11, 30, 9, 5).toISOString(), now)).toBe('09:05');
    expect(formatWhen(new Date(2026, 11, 28, 9, 5).toISOString(), now)).toMatch(/28.*09:05/);
  });
});
