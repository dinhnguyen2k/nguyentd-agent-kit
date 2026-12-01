import * as Icons from 'lucide-react';

interface User {
  id: string;
}

export function CollisionIconsPage({ obj }: { obj: { Plus: string } }) {
  const m = new Map<string, number>();
  const { Plus } = obj;
  return (
    <div>
      {m.size}
      {Plus}
      <Icons.Map />
      <Icons.User />
      <Icons.Plus />
    </div>
  );
}
