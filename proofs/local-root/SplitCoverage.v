(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import ForegroundAcknowledgement.
Import ListNotations.

(* One obligation uses offsets in one immutable stored representation.
   The caller has checked identity, bytes, bounds and durable ordering. *)
Record span := Span { lo : nat; hi : nat }.
Fixpoint ordered (xs : list span) : Prop :=
  match xs with
  | [] => True
  | r :: rs => Forall (fun s => lo r <= lo s) rs /\ ordered rs
  end.
Fixpoint sweep (xs : list span) (cursor limit : nat) : bool :=
  match xs with
  | [] => limit <=? cursor
  | r :: rs => if lo r <=? cursor
               then sweep rs (Nat.max cursor (hi r)) limit
               else limit <=? cursor
  end.
Definition covers xs cursor limit := forall i, cursor <= i < limit ->
  exists r, In r xs /\ lo r <= i < hi r.

Theorem sweep_exact xs cursor limit : ordered xs ->
  (sweep xs cursor limit = true <-> covers xs cursor limit).
Proof.
  revert cursor. induction xs as [|r rs IH]; intros c H.
  - simpl. rewrite Nat.leb_le. split; [intros L i I; lia|].
    intro C. destruct (le_lt_dec limit c); [assumption|].
    destruct (C c ltac:(lia)) as [t [[] _]].
  - destruct H as [O Tail]. cbn [sweep]. destruct (lo r <=? c) eqn:E.
    + apply Nat.leb_le in E. rewrite (IH _ Tail). split.
      * intros C i I. destruct (lt_dec i (hi r)).
        -- exists r. split; [now left|lia].
        -- destruct (C i ltac:(lia)) as [s [S B]].
           exists s. split; [now right|exact B].
      * intros C i I. destruct (C i ltac:(lia)) as [s [[<-|S] B]]; [lia|].
        now exists s.
    + apply Nat.leb_gt in E. rewrite Nat.leb_le. split; [intros L i I; lia|].
      intro C. destruct (le_lt_dec limit c); [assumption|].
      destruct (C c ltac:(lia)) as [s [[<-|S] B]]; [lia|].
      rewrite Forall_forall in O. specialize (O s S). lia.
Qed.

(* Each key names a distinct required allocation birth, role and member
   under the exact ticket. Do not infer this list from returned fragments. *)
Record obligation := Need { key : nat; size : nat }.
Section Prepared.
Variable rows : ticket -> nat -> list span.
Variable t : ticket.
Definition complete_role r := sweep (rows t (key r)) 0 (size r).
(* For a data-bearing dependency only. A hole has its own mapping proof. *)
Definition prepared required := (0 <? length required) && forallb complete_role required.
Theorem every_role required :
  (forall r, In r required -> ordered (rows t (key r))) ->
  (prepared required = true <-> required <> [] /\ forall r, In r required ->
    covers (rows t (key r)) 0 (size r)).
Proof.
  intro O. unfold prepared, complete_role.
  rewrite andb_true_iff, Nat.ltb_lt, forallb_forall.
  assert (N : 0 < length required <-> required <> []).
  { destruct required; simpl; split; intro H; [lia|contradiction|discriminate|lia]. }
  rewrite N. split; intros [A H]; split; [exact A| |exact A|]; intros r R.
  - exact (proj1 (sweep_exact _ _ _ (O r R)) (H r R)).
  - exact (proj2 (sweep_exact _ _ _ (O r R)) (H r R)).
Qed.
End Prepared.

Definition partial (_ : ticket) (k : nat) :=
  if k =? 0 then [Span 0 4; Span 4 8] else [Span 0 4; Span 0 4].
Example same_total_different_coverage t :
  prepared partial t [Need 0 8; Need 1 8] = false.
Proof. reflexivity. Qed.

Print Assumptions sweep_exact.
Print Assumptions every_role.
