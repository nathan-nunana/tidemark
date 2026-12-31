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
  const [open, setOpen] = useState<number | null>(null);
  return (
    <div className="max-w-[1080px] px-6 pt-6 pb-10">
      <p className="text-t2 mt-0 mb-4 max-w-[64ch]">
        What agents asked through <code>tm mcp</code> in the last 24 hours, the reads Tidemark
        answered, and what each one got back. Agents see only their teams&apos; changes.
      </p>
      <ul className="bg-surface m-0 list-none overflow-hidden rounded-2xl p-0">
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
      </ul>
      {truncated && (
        <p className="text-t3 mt-3 mb-0">
          Older calls from the last 24 hours aren&apos;t shown. The read audit log at{' '}
          <code>/v1/audit</code> has every read.
        </p>
      )}
    </div>
  );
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
  return (
    <li className="border-line border-b last:border-b-0">
      <button
        type="button"
        aria-expanded={open}
        onClick={onToggle}
        className="hover:bg-hover flex w-full flex-wrap items-center gap-x-4 gap-y-1.5 px-[18px] py-3 text-left"
      >
        <span className="text-t3 tabular-nums">{formatWhen(call.at)}</span>
        <span className="min-w-0 flex-[1_1_320px]">
          <span className="block font-semibold">{describeQuestion(call)}</span>
          <span className="text-t3 block">
            Asked by {call.agent}
            {call.tool !== undefined && <> with {call.tool}</>}
          </span>
        </span>
        {last !== undefined && (
          <span className="text-t2 flex-[0_1_260px] text-right">{describeAnswer(last)}</span>
        )}
      </button>
      {open && (
        <ol className="m-0 flex list-none flex-col gap-1.5 px-[18px] pt-1 pb-4">
          {call.reads.map((read) => (
            <ReadItem key={read.at + read.path} read={read} />
          ))}
        </ol>
      )}
    </li>
  );
}

function ReadItem({ read }: { read: AgentRead }) {
  const lines = answerLines(read);
  return (
    <li className="bg-well rounded-lg px-3.5 py-2.5">
      <div className="flex flex-wrap gap-x-4 gap-y-0.5">
        <code className="text-t2 min-w-0 flex-[1_1_320px] break-all">GET {read.path}</code>
        <span className="text-t2">{describeAnswer(read)}</span>
      </div>
      {lines.length > 0 && (
        <ul className="mt-2 mb-0 flex list-none flex-col gap-1 p-0">
          {lines.map((line) => (
            <li key={line.key} className="flex flex-wrap gap-x-4">
              <span className="text-t3 flex-[0_0_84px] tabular-nums">{line.lead}</span>
              <span className="min-w-0 flex-[1_1_320px]">
                {line.text}
                {line.detail !== undefined && line.detail !== '' && (
                  <span className="text-t3 block">{line.detail}</span>
                )}
              </span>
            </li>
          ))}
        </ul>
      )}
      {read.answer !== null && (
        <details className="mt-2">
          <summary className="text-t3 hover:text-t1 cursor-pointer">Answer as sent</summary>
          <pre className="text-secondary bg-panel mt-1.5 mb-0 max-h-80 overflow-auto rounded-lg p-3">
            {JSON.stringify(read.answer, null, 2)}
          </pre>
        </details>
      )}
    </li>
  );
}
