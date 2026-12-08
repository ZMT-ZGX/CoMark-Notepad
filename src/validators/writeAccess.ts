'use strict';

import { s } from './schema';

const RedeemPassphraseSchema = s.object({
  // Bounded so a client cannot push a multi-megabyte string through the
  // constant-time comparison on every attempt.
  passphrase: s.string().min(1).max(256),
});

export { RedeemPassphraseSchema };
