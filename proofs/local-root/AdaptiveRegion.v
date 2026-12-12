(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One bounded region, after applying the requested edit. A None slot is
   a hole, not a stored zero. A reference includes all required offset,
   identity and integrity information. The bitmap optimization below may
   omit offsets only on a region of whole, one-block objects. *)
Section Region.
Context {Ref : Type}.
Definition occupancy (rows : list (option Ref)) :=
  map (fun r => match r with Some _ => true | None => false end) rows.
Fixpoint refs (rows : list (option Ref)) :=
  match rows with
  | [] => []
  | None :: rest => refs rest
  | Some r :: rest => r :: refs rest
  end.
Fixpoint unpack (bits : list bool) (packed : list Ref) : option (list (option Ref)) :=
  match bits, packed with
  | [], [] => Some []
  | false :: tail, rs => option_map (cons None) (unpack tail rs)
  | true :: tail, r :: rs => option_map (cons (Some r)) (unpack tail rs)
  | _, _ => None
  end.

Theorem pack_preserves_every_slot rows :
  unpack (occupancy rows) (refs rows) = Some rows.
Proof. induction rows as [|[r|] rest IH]; simpl; now try rewrite IH. Qed.

Theorem decoded_image_is_exact bits packed rows :
  unpack bits packed = Some rows -> occupancy rows = bits /\ refs rows = packed.
Proof.
  revert packed rows. induction bits as [|[|] tail IH]; intros packed rows.
  - destruct packed; simpl; intros [= <-]; auto.
  - destruct packed as [|r rs]; simpl; [discriminate|].
    destruct (unpack tail rs) as [rest|] eqn:E; [|discriminate].
    intros [= <-]. destruct (IH _ _ E) as [A B]. simpl. now rewrite A, B.
  - simpl. destruct (unpack tail packed) as [rest|] eqn:E; [|discriminate].
    intros [= <-]. destruct (IH _ _ E) as [A B]. simpl. now rewrite A, B.
Qed.
End Region.

(* Compare like-for-like logical bytes for n independent blocks in 256
   slots. Equal fixed framing cancels. Not a service or I/O cost model. *)
Theorem packed_is_smaller n : 32 + 64 * n < 72 * n <-> 4 < n.
Proof. lia. Qed.

(* Both shapes refer to the same *next* logical state. Eligibility
   includes representation bounds and reservation of the entire transition.
   A mandatory split cannot wait for optional serving evidence. *)
Inductive choice := Keep | Replace | Refuse.
Definition choose (current_ok next_ok payback : bool) :=
  if current_ok then if next_ok && payback then Replace else Keep
  else if next_ok then Replace else Refuse.

Theorem legal_or_refuse current_ok next_ok payback :
  match choose current_ok next_ok payback with
  | Keep => current_ok = true
  | Replace => next_ok = true /\ (current_ok = false \/ payback = true)
  | Refuse => current_ok = false /\ next_ok = false
  end.
Proof. destruct current_ok, next_ok, payback; simpl; auto. Qed.

(* A lower bound on saved work must exceed the conversion plus a margin.
   In a fixed context even a sequence across several shapes has a budget.
   This is not a bound for reversing loads or mandatory transitions. *)
Inductive improvements (margin : nat) : nat -> nat -> nat -> Prop :=
| stay cost : improvements margin cost cost 0
| switch start next final move spend :
    next + move + margin < start ->
    improvements margin next final spend ->
    improvements margin start final (S margin + move + spend).

Theorem optional_changes_cannot_cycle margin start final spend :
  improvements margin start final spend -> final + spend <= start.
Proof. intro H. induction H; lia. Qed.

Print Assumptions pack_preserves_every_slot.
Print Assumptions decoded_image_is_exact.
Print Assumptions packed_is_smaller.
Print Assumptions legal_or_refuse.
Print Assumptions optional_changes_cannot_cycle.
