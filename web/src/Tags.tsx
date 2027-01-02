import type { Tag } from './changes.ts';

const TONE: Record<Tag['tone'], string> = {
  plain: 'border-line text-t2 border',
  late: 'bg-affected-bg text-t1',
  failing: 'bg-failing-bg text-failing font-semibold',
};

/** What is worth flagging about a change set, as small labelled tags. */
export function Tags({ tags }: { tags: readonly Tag[] }) {
  return tags.map((tag) => (
    <span
      key={tag.text}
      className={`text-secondary mr-1.5 inline-block rounded-sm px-1.5 leading-5 whitespace-nowrap ${TONE[tag.tone]}`}
    >
      {tag.text}
    </span>
  ));
}
