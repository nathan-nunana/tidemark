import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from './App.tsx';
import { change } from './test-changes.ts';

function stubFetch(response: Response | Error) {
  vi.stubGlobal(
    'fetch',
    vi.fn(() => (response instanceof Error ? Promise.reject(response) : Promise.resolve(response))),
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
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Unreachable: No response from the Tidemark server',
    );
  });

  it('switches screens from the navigation', () => {
    stubFetch(new TypeError('Failed to fetch'));
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Sources' }));
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sources');
    expect(screen.getByRole('button', { name: 'Sources' })).toHaveAttribute('aria-current', 'page');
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
      revision: '9f2c4e1',
      occurred_at: '2026-12-30T02:02:00Z',
    }),
    change({
      id: 'rollout',
      change_set_id: 'release',
      summary: 'Rollout finished',
      revision: '9f2c4e1',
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

  function stubRoutes(changes: Response | Error) {
    vi.stubGlobal(
      'fetch',
      vi.fn((url: string) => {
        if (url === '/healthz')
          return Promise.resolve(Response.json({ status: 'ok', version: '0.0.0' }));
        return changes instanceof Error ? Promise.reject(changes) : Promise.resolve(changes);
      }),
    );
  }

  function openChanges() {
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Changes' }));
  }

  it('lists change sets newest first and marks changes outside CI', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    expect(await screen.findByRole('heading', { name: '3 events, 2 changes' })).toBeInTheDocument();
    const rows = screen.getAllByRole('button', { expanded: false });
    expect(rows.map((r) => r.textContent)).toEqual([
      expect.stringContaining('Database port closed'),
      expect.stringContaining('payments 1.43 merged'),
    ]);
    expect(rows[0]).toHaveTextContent('Outside CI');
    expect(rows[1]).not.toHaveTextContent('Outside CI');
  });

  it('filters by source', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    fireEvent.click(await screen.findByRole('button', { name: 'AWS 1' }));
    expect(screen.getAllByRole('button', { expanded: false })).toHaveLength(1);
    expect(screen.queryByText('payments 1.43 merged')).not.toBeInTheDocument();
  });

  it('expands a change set to its events and labels late ones', async () => {
    stubRoutes(Response.json({ changes: demo }));
    openChanges();
    fireEvent.click(await screen.findByRole('button', { name: /Database port closed/ }));
    expect(screen.getByText(/Received at/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /payments 1.43 merged/ }));
    expect(screen.getByText('Rollout finished')).toBeInTheDocument();
    expect(screen.queryByText(/Received at/)).not.toBeInTheDocument();
  });

  it('says in words when changes cannot be loaded', async () => {
    stubRoutes(new TypeError('Failed to fetch'));
    openChanges();
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Could not load changes: No response from the Tidemark server',
    );
  });
});
