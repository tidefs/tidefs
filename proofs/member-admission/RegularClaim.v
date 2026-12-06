(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool.
Import ListNotations.
(* Locks are attached to a regular backing identity, not to the published
   dataset, interface or spelled path. A second open description must acquire
   its own lock. The kernel, not this model, arbitrates the acquisition. *)
Inductive lock_mode := Shared | Exclusive.
Definition mode (write:bool) := if write then Exclusive else Shared.
Definition coexist a b := match a,b with Shared,Shared=>true | _,_=>false end.
Theorem modes_refine a b : coexist (mode a) (mode b)=true <-> a=false /\ b=false.
Proof. destruct a,b; simpl; intuition discriminate. Qed.

(* One entry per independent open description on the same backing identity.
   Successful flock must satisfy compatibility; closing removes one entry. *)
Inductive close_one (m:lock_mode) : list lock_mode -> list lock_mode -> Prop :=
| here xs : close_one m (m::xs) xs
| later h xs ys : close_one m xs ys -> close_one m (h::xs) (h::ys).
Inductive reached : list lock_mode -> Prop :=
| empty : reached []
| acquire w xs : reached xs -> Forall (fun old => coexist (mode w) old=true) xs -> reached (mode w::xs)
| closed m xs ys : reached xs -> close_one m xs ys -> reached ys.
Lemma close_readers xs ys m : close_one m xs ys -> Forall (eq Shared) xs -> Forall (eq Shared) ys.
Proof. induction 1; intro F; inversion F; subst; auto. Qed.
Theorem regular_exclusion xs : reached xs -> Forall (eq Shared) xs \/ xs=[Exclusive].
Proof. induction 1 as [|w xs R IH F|m xs ys R IH C]; [left;constructor| |].
 - destruct w; cbn in *.
   + right. destruct xs as [|h tl]; [reflexivity|]. inversion F as [|? ? E _]. destruct h; discriminate.
   + left;constructor;[reflexivity|]. eapply Forall_impl;[|exact F]. intros x H; destruct x; congruence.
 - destruct IH as [F| ->]; [left;eapply close_readers;eassumption|]. inversion C; subst; [left;constructor|]. match goal with H: close_one _ [] _ |- _ => inversion H end.
Qed.
Inductive kernel_result (E:Type) := Taken | WouldBlock | Failed (err:E).
Arguments Taken {E}. Arguments WouldBlock {E}. Arguments Failed {E}.
Inductive decision (F E:Type) := Continue (file:F) | Busy | Io (err:E).
Arguments Continue {F E}. Arguments Busy {F E}. Arguments Io {F E}.
Definition claim {F E} (file:F) (k:kernel_result E) : decision F E := match k with
 | Taken=>Continue file | WouldBlock=>Busy | Failed e=>Io e end.
Theorem same_file_only {F E} (file other:F) (k:kernel_result E) :
  claim file k=Continue other <-> k=Taken /\ file=other.
Proof. destruct k; cbn; split; [inversion 1;auto|intros [_ ->];reflexivity|
 discriminate|intros [H _];discriminate|discriminate|intros [H _];discriminate]. Qed.
Theorem only_contention_is_busy {F E} (file:F) (k:kernel_result E) : claim file k=Busy <-> k=WouldBlock.
Proof. destruct k; cbn; split;congruence. Qed.
Theorem io_preserves_error {F E} (file:F) (k:kernel_result E) e : claim file k=Io e <-> k=Failed e.
Proof. destruct k; cbn; split;congruence. Qed.
(* Only the acquired description can enter size/label checks or initialization. *)
Definition after {S F E} (s:S) (f:F) (k:kernel_result E) (enter:F->S->S) := match claim f k with
 | Continue held=>enter held s | _=>s end.
Theorem busy_stutters {S F E} (s:S) (f:F) enter : after s f (@WouldBlock E) enter=s.
Proof. reflexivity. Qed.
Theorem failed_stutters {S F E} (s:S) (f:F) (e:E) enter : after s f (Failed e) enter=s.
Proof. reflexivity. Qed.
