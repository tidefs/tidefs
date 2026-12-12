(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* One shared resource owner and accounting epoch. Samples are cumulative
   eligible demand, not optional work. The charge covers the whole attempt,
   including abandonment; claims stay live until exact terminal collection.
   Evidence, permissions and service floors are separate admission gates. *)
Definition pins := list (nat * nat).
Fixpoint held (xs : pins) :=
  match xs with [] => 0 | (_,amount) :: rest => amount + held rest end.
Definition release id (xs : pins) := filter (fun p => negb (fst p =? id)) xs.
Record account := Sums { seen : nat; bank : nat; fresh : nat; live : pins }.
Definition fits burst limit s := bank s <= burst /\ held (live s) <= limit.

Section Budget.
Variables rate burst limit : nat.
(* rate units of eligible demand pay for one unit of optional work.
   A stale sample, refusal or timeout may leave the account unchanged. *)
Inductive step : account -> nat -> account -> Prop :=
  | observe s total : seen s <= total -> step s 0
      (Sums total (Nat.min burst (bank s + (total - seen s))) (fresh s) (live s))
  | invalidate s total : seen s <= total -> step s 0
      (Sums total 0 (fresh s) (live s))
  | issue s work peak : 0 < rate -> 0 < work -> rate * work <= bank s ->
      peak + held (live s) <= limit -> step s work
      (Sums (seen s) (bank s - rate * work) (S (fresh s)) ((fresh s,peak)::live s))
  | collect s id : step s 0 (Sums (seen s) (bank s) (fresh s) (release id (live s)))
  | idle s : step s 0 s.

Inductive run : account -> nat -> account -> Prop :=
  | stop s : run s 0 s
  | more s t u x y : step s x t -> run t y u -> run s (x+y) u.

Lemma release_never_increases id xs : held (release id xs) <= held xs.
Proof.
  unfold release. induction xs as [|[k n] xs IH]; simpl; [lia|].
  destruct (negb (k =? id)); simpl; lia.
Qed.
Lemma one s w t : step s w t -> fits burst limit s ->
  fits burst limit t /\ seen s <= seen t /\
  rate*w + bank t + seen s <= bank s + seen t.
Proof.
  intros H F. destruct H; unfold fits in *; simpl in *;
    try pose proof (release_never_increases id (live s)); lia.
Qed.

(* Any interval, regardless of demand reversals or abandoned attempts. *)
Theorem interval_bound s w t : run s w t -> fits burst limit s ->
  fits burst limit t /\ seen s <= seen t /\
  rate*w + bank t + seen s <= bank s + seen t.
Proof.
  intro R. induction R as [|s t u x y H _ IH]; intro F.
  - rewrite Nat.mul_0_r. auto with arith.
  - destruct (one _ _ _ H F) as [T [A B]]. destruct (IH T) as [U [C D]].
    rewrite Nat.mul_add_distr_l. split; [exact U|lia].
Qed.
Corollary no_self_funding s w t : run s w t -> fits burst limit s ->
  0 < rate -> seen t = seen s -> bank s = 0 -> w = 0.
Proof. intros R F. pose proof (interval_bound _ _ _ R F). nia. Qed.

(* An absent retired ticket stays absent even through later issues. *)
Definition absent id s := ~ In id (map fst (live s)).
Lemma released id xs : ~ In id (map fst (release id xs)).
Proof.
  unfold release. rewrite in_map_iff. intros [[k n] [E H]].
  apply filter_In in H as [_ H]. simpl in *. subst. now rewrite Nat.eqb_refl in H.
Qed.
Lemma stays_absent id s w t : step s w t -> id < fresh s -> absent id s ->
  id < fresh t /\ absent id t.
Proof.
  intros H L N. destruct H; unfold absent in *; simpl in *; try tauto.
  - split; [lia|]. intuition lia.
  - split; [assumption|]. rewrite in_map_iff. intros [p [E K]].
    apply filter_In in K as [K _]. apply N. apply in_map_iff. eauto.
Qed.
Lemma release_absent id xs : ~ In id (map fst xs) -> release id xs = xs.
Proof.
  unfold release. induction xs as [|[k n] xs IH]; simpl; intro N; [reflexivity|].
  assert ((k =? id) = false) as E by (apply Nat.eqb_neq; tauto).
  rewrite E, IH; [reflexivity|tauto].
Qed.
Theorem late_completion id s w t :
  run (Sums (seen s) (bank s) (fresh s) (release id (live s))) w t ->
  id < fresh s -> release id (live t) = live t.
Proof.
  assert (P : forall a x b, run a x b -> id < fresh a -> absent id a -> absent id b).
  { intros a x b R. induction R as [|a mid b x y H _ IH]; [auto|].
    intros L N. destruct (stays_absent _ _ _ _ H L N). auto. }
  intros R L. apply release_absent. exact (P _ _ _ R L (released id (live s))).
Qed.
End Budget.

(* 16 units earn one attempt costing four at rate four. Returning all
   workspace and sampling the same high water cannot buy the reverse move. *)
Example paid_abort : run 4 16 6 (Sums 0 0 0 []) 4 (Sums 16 0 1 []).
Proof.
  eapply more with (x:=0) (y:=4); [apply observe with (total:=16); simpl; lia|].
  eapply more with (x:=4) (y:=0); [apply issue with (peak:=6); simpl; lia|].
  eapply more with (x:=0) (y:=0); [apply collect with (id:=0)|constructor].
Qed.

Print Assumptions interval_bound.
Print Assumptions no_self_funding.
Print Assumptions late_completion.
