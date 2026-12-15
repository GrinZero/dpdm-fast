import State from './state';

const Kind = { Auth: 'auth' };
const wrap = (fn: (s: string) => unknown) => fn;

export const guide = wrap((kind) => {
  switch (kind) {
    case Kind.Auth: {
      return <State />;
    }
    default:
      return null;
  }
});
