import { Panel } from './Panel.tsx';
import { type ReactNode, useState } from 'react';
import {
  type AgentCall,
  type AgentRead,
  answerLines,
  describeAnswer,
  describeQuestion,
  useAgentCalls,
} from './agent-calls.ts';
import { formatWhen } from './sources.ts';

export function AgentScreen() {
  const calls = useAgentCalls();

  switch (calls.state) {
    case 'loading':
      return <Message>Loading what agents asked</Message>;
    case 'admins-only':
      return <Message>Only admins can see what agents asked.</Message>;
    case 'failed':
      return (
        <Message>
          <span role="status" className="text-failing">
            Could not load what agents asked: {calls.reason}
          </span>
        </Message>
      );
    case 'loaded':
      return calls.calls.length === 0 ? (
        <Message>
          <span className="max-w-md">
            No agent has asked anything in the last 24 hours. Connect one with <code>tm mcp</code>{' '}
            and an agent token, as the install guide describes.
          </span>
        </Message>
      ) : (
        <CallList calls={calls.calls} truncated={calls.truncated} />
      );
  }
}

function Message({ children }: { children: ReactNode }) {
  return (
    <div className="text-t3 flex h-full items-center justify-center p-6 text-center">
      {children}
    </div>
  );
}

function CallList({ calls, truncated }: { calls: AgentCall[]; truncated: boolean }) {
  // The latest call opens, so the screen shows what a call looks like.
  const [open, setOpen] = useState<number | null>(0);
  return (
    <div className="px-3 pb-3">
      <Panel
        title="Calls"
        info={`${String(calls.length)} in the last 24 hours`}
        body="min-h-0 flex-1 px-3 pb-3"
      >
        <p className="text-t3 mt-0 mb-2.5 max-w-[80ch]">
          What people&apos;s agents asked through <code>tm mcp</code>, the reads Tidemark answered,
          and what each got back. Agents see only their person&apos;s teams&apos; changes.
        </p>
        <div className="grid gap-2">
          {calls.map((call, index) => (
            <CallRow
              key={`${call.agent}${call.at}${String(index)}`}
              call={call}
              open={open === index}
              onToggle={() => {
                setOpen(open === index ? null : index);
              }}
            />
          ))}
        </div>
        {truncated && (
          <p className="text-t3 mt-3 mb-0">
            Older calls from the last 24 hours aren&apos;t shown. The read audit log at{' '}
            <code>/v1/audit</code> has every read.
          </p>
        )}
      </Panel>
    </div>
  );
}

const clockWithSeconds = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
});

/** A size in bytes as people read it: bytes, then KB with one decimal. */
export function formatSize(bytes: number): string {
  return bytes < 1024 ? `${String(bytes)} B` : `${(bytes / 1024).toFixed(1)} KB`;
}

function CallRow({
  call,
  open,
  onToggle,
}: {
  call: AgentCall;
  open: boolean;
  onToggle: () => void;
}) {
  const last = call.reads.at(-1);
  const lines = last ? answerLines(last) : [];
  return (
    <article className="bg-page border-line rounded-sm border">
      <button
        type="button"
        aria-expanded={open}
        onClick={onToggle}
        className="hover:bg-hover grid w-full grid-cols-[64px_minmax(0,1fr)_auto] gap-x-3.5 gap-y-0.5 rounded-sm px-3 py-2.5 text-left max-md:grid-cols-1"
      >
        <span className="text-t3 tabular-nums">{formatWhen(call.at)}</span>
        <span className="min-w-0">
          <span className="block font-semibold">{describeQuestion(call)}</span>
          <span className="text-t3 block">
            Asked by {call.agent}
            {call.tool !== undefined && <> with {call.tool}</>}
          </span>
        </span>
        {last !== undefined && (
          <span className="text-t1 max-w-[320px] text-right max-md:text-left">
            {describeAnswer(last)}
          </span>
        )}
      </button>
      {open && (
        <div className="border-line grid gap-3 border-t py-3 pr-3.5 pl-[92px] max-md:pl-3.5">
          <section aria-label="Reads Tidemark answered">
            <h3 className="text-t3 m-0 mb-1 text-xs font-semibold">
              {call.reads.length === 1
                ? '1 read Tidemark answered'
                : `${String(call.reads.length)} reads Tidemark answered`}
            </h3>
            <ul className="m-0 grid list-none p-0">
              {call.reads.map((read) => (
                <ReadItem key={read.at + read.path} read={read} />
              ))}
            </ul>
          </section>
          {lines.length > 0 && (
            <section aria-label="What it got back">
              <h3 className="text-t3 m-0 mb-1 text-xs font-semibold">What it got back</h3>
              <ul className="m-0 grid list-none p-0">
                {lines.map((line) => (
                  <li key={line.key} className="grid grid-cols-[84px_minmax(0,1fr)] py-1">
                    <b className="text-accent font-semibold tabular-nums">{line.lead}</b>
                    <span className="min-w-0">
                      {line.text}
                      {line.detail !== undefined && line.detail !== '' && (
                        <span className="text-t3 block">{line.detail}</span>
                      )}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          )}
          {last?.answer !== null && last?.answer !== undefined && (
            <details>
              <summary className="text-t3 hover:text-t1 cursor-pointer">Answer as sent</summary>
              <pre className="text-secondary bg-well mt-1.5 mb-0 max-h-80 overflow-auto rounded-sm p-3">
                {JSON.stringify(last.answer, null, 2)}
              </pre>
            </details>
          )}
        </div>
      )}
    </article>
  );
}

function ReadItem({ read }: { read: AgentRead }) {
  const ok = read.status >= 200 && read.status < 300;
  return (
    <li className="grid grid-cols-[70px_minmax(0,1fr)_auto_auto] gap-3 py-1.5">
      <span className="text-t3 tabular-nums">{clockWithSeconds.format(new Date(read.at))}</span>
      <code className="min-w-0 break-all">GET {read.path}</code>
      <span className={ok ? 'text-t3' : 'text-failing font-semibold'}>
        {ok ? read.status : `${String(read.status)}, failed`}
      </span>
      <span className="text-t3 tabular-nums">{formatSize(read.answer_bytes)}</span>
    </li>
  );
}
