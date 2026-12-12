(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import PublicationBudget.
Import ListNotations.

(* One coordinate of a fixed, ordered maintenance plan. A leaf must cover
   its peak including every losing cut and recovery, and cannot use its own
   return to pay for its debit. Only guaranteed reusable returns count. *)
Record segment := Segment { peak : nat; debit : nat; give : nat }.
Definition leaf bound spent released := Segment (Nat.max bound spent) spent released.
Definition need b after := Nat.max (peak b) (debit b + after - give b).
Definition join a b := Segment (need a (peak b))
  (debit a + debit b) (give a + give b).

(* The tree groups adjacent segments, never reorders them. A segment's
   gross debit may exceed its peak because it contains internal returns. *)
Theorem ordered_join a b after : need (join a b) after = need a (need b after).
Proof. unfold join, need. cbn [peak debit give]. lia. Qed.
Definition summarize := fold_right join (Segment 0 0 0).
Theorem ordered_split left right after :
  need (summarize (left ++ right)) after =
  need (summarize left) (need (summarize right) after).
Proof.
  unfold summarize. induction left as [|a l IH].
  - cbn [app fold_right]. unfold need. cbn [peak debit give]. lia.
  - cbn [app fold_right]. now rewrite !ordered_join, IH.
Qed.

(* Independent forward test: do not credit anything before a verified step.
   The plan excludes uncertain outcomes; callers must stop and reconcile. *)
Fixpoint runs (plan : list segment) n after : Prop :=
  match plan with
  | [] => after <= n
  | b :: rest => peak b <= n /\ debit b <= n /\
      runs rest (n - debit b + give b) after
  end.
Theorem exact_runway plan n after :
  Forall (fun b => debit b <= peak b) plan ->
  (need (summarize plan) after <= n <-> runs plan n after).
Proof.
  intro H. revert n. induction H as [|b rest B _ IH]; intro n.
  - unfold summarize, need. simpl. lia.
  - cbn [summarize fold_right runs]. rewrite ordered_join, <- IH.
    unfold need, summarize. lia.
Qed.

(* At an independently replayable boundary, retain the whole budget for
   every accepted sibling, even if a subsequent optional cleanup refuses. *)
Theorem stop_with_grants {K} (k : K) claims plan n :
  Forall (fun b => debit b <= peak b) plan ->
  need (summarize plan) (charge k claims) <= n ->
  exists left, runs plan n left /\ (forall q, In q claims ->
    held k claims + extra (q k) <= left).
Proof.
  intros H N. exists (charge k claims). split.
  - now apply exact_runway.
  - exact (proj2 (proj1 (exact_turn_budget k claims _ ) (Nat.le_refl _))).
Qed.

(* Keep four sibling units through both phases. Deletion uses two more.
   Required publication uses three, then returns six. Net gain is one. *)
Definition handoff := [leaf 6 2 0; leaf 7 3 6].
Example short_before_release :
  need (summarize handoff) 4 = 9 /\ ~ runs handoff 8 4 /\ runs handoff 9 4.
Proof. unfold handoff, summarize, need, leaf, join. simpl. lia. Qed.

Print Assumptions ordered_split.
Print Assumptions exact_runway.
Print Assumptions stop_with_grants.
