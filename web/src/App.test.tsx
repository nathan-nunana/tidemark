import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from './App.tsx';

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
});
