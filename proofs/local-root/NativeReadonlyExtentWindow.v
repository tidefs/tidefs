(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The adapter supplies the selected extent rounded inward to whole pages
   and a fixed, aligned batch window containing the first page. All
   intervals are half-open. Work in pages; byte alignment is a premise. *)
Record Interval := interval { low : nat; high : nat }.
Definition covers (outer inner : Interval) :=
  low outer <= low inner /\ high inner <= high outer.
Definition intersect (a b : Interval) :=
  interval (Nat.max (low a) (low b)) (Nat.min (high a) (high b)).
Definition plan (extent batch request : Interval) : option Interval :=
  let window := intersect extent batch in
  if (low window <=? low request) && (high request <=? high window)
  then Some window else None.

Lemma planned_window extent batch request window :
  plan extent batch request = Some window ->
  covers extent window /\ covers batch window /\ covers window request.
Proof.
  unfold plan; destruct ((_ <=? _) && (_ <=? _)) eqn:H; try discriminate.
  intros E; injection E as <-; apply andb_true_iff in H as [L R].
  apply Nat.leb_le in L; apply Nat.leb_le in R.
  unfold covers, intersect in *; simpl in *.
  pose proof (Nat.le_max_l (low extent) (low batch)).
  pose proof (Nat.le_max_r (low extent) (low batch)).
  pose proof (Nat.le_min_l (high extent) (high batch)).
  pose proof (Nat.le_min_r (high extent) (high batch)).
  tauto.
Qed.

(* Linux may stop expansion on an occupied page or on allocation failure.
   The resulting request is still a contiguous set of locked pages. This
   does not model Linux allocation, locking or verification of file bytes. *)
Lemma partial_expansion extent batch request window result :
  plan extent batch request = Some window ->
  covers window result -> covers result request -> low request < high request ->
  covers extent result /\ high result - low result <= high batch - low batch /\
  low result < high result.
Proof.
  intros P W R H; apply planned_window in P as [[E0 E1] [[B0 B1] _]].
  unfold covers in *; lia.
Qed.

Lemma straddling_request_not_expanded extent batch request :
  (low request < low extent \/ high extent < high request) ->
  plan extent batch request = None.
Proof.
  intros H; destruct (plan extent batch request) eqn:E; [|reflexivity].
  apply planned_window in E as [[L R] [_ [L' R']]]; lia.
Qed.

Print Assumptions planned_window.
Print Assumptions partial_expansion.
Print Assumptions straddling_request_not_expanded.
