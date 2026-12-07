(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Evidence is produced by the raw member's header, range and footer checks;
   a deletion additionally needs the digest of the complete delete record.
   Payload authentication remains independent. Addresses are deliberately
   absent: placement recovery and the durability frontier count different facts. *)
Record record := { birth : nat; framed : bool }.
Definition admits next r := Nat.eqb (birth r) next && framed r.
Fixpoint recover (next : nat) (suffix : list record) : nat :=
  match suffix with
  | [] => next
  | r :: rest => if admits next r then recover (S next) rest else next
  end.

Theorem no_credit_past_bad_record next r rest :
  birth r <> next \/ framed r = false ->
  recover next (r :: rest) = next.
Proof.
  simpl. unfold admits. intros [N|F].
  - now rewrite (proj2 (Nat.eqb_neq _ _) N).
  - now rewrite F, andb_false_r.
Qed.

Theorem ordered_framed_prefix_preserves_required_frontier next prefix suffix :
  (forall i r, nth_error prefix i = Some r -> birth r = next + i /\ framed r = true) ->
  recover next (prefix ++ suffix) = recover (next + length prefix) suffix.
Proof.
  revert next. induction prefix as [|r prefix IH]; intros next H; simpl.
  - now rewrite Nat.add_0_r.
  - destruct (H 0 r eq_refl) as [B F]. unfold admits. rewrite B, Nat.add_0_r, Nat.eqb_refl, F.
    rewrite IH.
    + now rewrite Nat.add_succ_r.
    + intros i record P. specialize (H (S i) record P). rewrite Nat.add_succ_r in H. exact H.
Qed.

Theorem torn_or_stale_record_cannot_meet_later_commit next prefix r suffix required :
  (forall i r, nth_error prefix i = Some r -> birth r = next + i /\ framed r = true) ->
  birth r <> next + length prefix \/ framed r = false ->
  next + length prefix < required ->
  recover next (prefix ++ r :: suffix) < required.
Proof.
  intros P R C. now rewrite ordered_framed_prefix_preserves_required_frontier,
    no_credit_past_bad_record.
Qed.
