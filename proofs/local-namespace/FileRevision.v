(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Bool.Bool Lia.
Import ListNotations.

(* File references carry nonzero revisions. Equal revisions are valid. The
   upper bound is the containing frame's revision, not the pool head. *)
Inductive field := Birth | Child | Parent.
Inductive verdict := Admit | Future | BeforeBirth.
Inductive rule := Return (v : verdict) | Less (a b : field) (yes no : rule).
Definition window := Less Parent Child (Return Future)
  (Less Child Birth (Return BeforeBirth) (Return Admit)).
Definition value birth child parent f := match f with Birth => birth | Child => child | Parent => parent end : nat.
Fixpoint run birth child parent r := match r with Return v => v | Less x y yes no =>
  if value birth child parent x <? value birth child parent y then run birth child parent yes
  else run birth child parent no end.
Definition check b c p := run b c p window.
Lemma ranked_window b c p : check b c p =
  (if p <? c then Future else if c <? b then BeforeBirth else Admit).
Proof. reflexivity. Qed.
Ltac decide_window b c p :=
  rewrite ranked_window; destruct (Nat.ltb_spec p c), (Nat.ltb_spec c b);
  intuition (try discriminate; try lia).
Theorem window_exact b c p : check b c p = Admit <-> b <= c <= p.
Proof. decide_window b c p. Qed.
Theorem future_exact b c p : check b c p = Future <-> p < c.
Proof. decide_window b c p. Qed.
Theorem before_birth_exact b c p : check b c p = BeforeBirth <-> c <= p /\ c < b.
Proof. decide_window b c p. Qed.

(* A hole is not a frame reference. Its descriptor representation is checked
   separately. Direct files have no children. *)
Definition child_ok b root (slot : option nat) := match slot with None => true | Some c =>
  match check b c root with Admit => true | _ => false end end.
Definition file_ok birth table root slots := check birth root table = Admit /\ forallb (child_ok birth root) slots = true.
Theorem file_window_exact b table root slots : file_ok b table root slots <->
  b <= root <= table /\ forall c, In (Some c) slots -> b <= c <= root.
Proof.
  unfold file_ok. rewrite window_exact, forallb_forall. split.
  - intros [R All]. split; [exact R|]. intros c InC; specialize (All _ InC).
    apply window_exact; unfold child_ok in All; destruct (check b c root); congruence.
  - intros [R All]; split; [exact R|]. intros [c|] InC; [|reflexivity].
    unfold child_ok; rewrite (proj2 (window_exact _ _ _) (All _ InC)); reflexivity.
Qed.
(* Copy-on-write may carry forward arbitrary old chunks and holes and add
   chunks at the new root's revision. No requirement to rewrite old chunks. *)
Theorem cow_window b old_table old_root old_slots table root slots :
  file_ok b old_table old_root old_slots -> old_root <= root -> root <= table ->
  (forall c, In (Some c) slots -> In (Some c) old_slots \/ c = root) -> file_ok b table root slots.
Proof. rewrite !file_window_exact. intros [[B _] Old] R T Origin; split; [lia|].
  intros c InC; destruct (Origin _ InC) as [Kept | E]; [specialize (Old _ Kept)|subst c]; lia. Qed.
Corollary no_future_chunk b table root slots c : In (Some c) slots -> root < c -> ~ file_ok b table root slots.
Proof. intros InC Bad H; apply file_window_exact in H as [_ H]; specialize (H _ InC); lia. Qed.
