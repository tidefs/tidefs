(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Abstract the shared byte transcript and digest algorithm. A streaming
   pass restarts the logical length at zero; the scratch contents have no
   authority to add a prefix. This is not a kernel stack or crypto proof. *)
Section Scratch.
Context {Byte Digest : Type}.
Variable digest : list Byte -> Digest.
Variable bind_digest : Digest -> list Byte.

Definition pair (prefix payload before after : list Byte) :=
  let body := digest (prefix ++ payload) in
  (body, digest (prefix ++ bind_digest body ++ before ++ payload ++ after)).

Definition run (reserved : bool) (_ : list Byte)
    (prefix payload before after : list Byte) : option (Digest * Digest) :=
  if reserved then Some (pair prefix payload before after) else None.

Lemma reuse_has_no_authority stale prefix payload before after :
  run true stale prefix payload before after = run true [] prefix payload before after.
Proof. reflexivity. Qed.

Lemma emission_and_verification_agree producer verifier prefix payload before after :
  run true producer prefix payload before after = run true verifier prefix payload before after.
Proof. reflexivity. Qed.

Lemma no_reservation_no_digest stale prefix payload before after :
  run false stale prefix payload before after = None.
Proof. reflexivity. Qed.
End Scratch.

Print Assumptions reuse_has_no_authority.
Print Assumptions emission_and_verification_agree.
Print Assumptions no_reservation_no_digest.
