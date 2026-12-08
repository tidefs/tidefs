(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* One leaf read under the Pool read authority. An observation names the
   complete object reference, not its logical slice or physical offset.
   A successful load authenticates the whole allocation. The model assumes
   an unchanged observation for each reference within this read only. *)
Section Read.
  Context {reference payload : Type}.
  Variable equal : forall a b : reference, {a = b} + {a <> b}.
  Variable load : reference -> option payload.

  Definition exact (entry : reference * payload) :=
    load (fst entry) = Some (snd entry).

  Fixpoint reuse r entries :=
    match entries with
    | nil => load r
    | (key, bytes) :: tail =>
        if equal r key then Some bytes else reuse r tail
    end.

  Theorem verified_slots_preserve_refusal r entries :
    Forall exact entries -> reuse r entries = load r.
  Proof.
    intro H. induction H as [|[key bytes] tail E H IH]; simpl.
    - reflexivity.
    - destruct (equal r key) as [-> | N]; [symmetry; exact E | exact IH].
  Qed.
End Read.
