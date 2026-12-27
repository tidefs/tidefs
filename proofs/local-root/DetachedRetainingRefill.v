(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.
Import ListNotations.

Inductive phase := Open | Frozen | Prepared | FirstChoice | Choices | Joined | Fenced.
Inductive step : phase -> phase -> Prop :=
| freeze : step Open Frozen
| verify_prepare : step Frozen Prepared
| select_first : step Prepared FirstChoice
| select_mate : step FirstChoice Choices
| verify_and_join : step Choices Joined
| abandon p : step p Fenced.

Definition may_spend_new_floor p := match p with Joined => true | _ => false end.
Definition may_mutate p := match p with Open | Joined => true | _ => false end.
Definition outside (writes retained : list nat) :=
  forall address, In address retained -> ~ In address writes.

Theorem no_new_floor_before_join p : may_spend_new_floor p = true -> p = Joined.
Proof. destruct p; cbn; congruence. Qed.

Theorem join_requires_mate p : step p Joined -> p = Choices.
Proof. intro H. inversion H. reflexivity. Qed.

Theorem abandoned_cut_never_allows_mutation : may_mutate Fenced = false.
Proof. reflexivity. Qed.

(* Old leases name exact addresses rather than a mutable active descriptor.
   Separately checking staging and the successor window against the same
   retained inventory protects those leases even if a pin stays held. *)
Theorem old_lease_survives
  (old next : nat -> nat) staged append retained address :
  outside staged retained -> outside append retained ->
  (forall a, ~ In a staged -> ~ In a append -> old a = next a) ->
  In address retained -> old address = next address.
Proof. intros Hstage Happend Hpres Hin. apply Hpres; auto. Qed.

Print Assumptions no_new_floor_before_join.
Print Assumptions join_requires_mate.
Print Assumptions abandoned_cut_never_allows_mutation.
Print Assumptions old_lease_survives.

(* The borrowed activation ticket is resampled at the two new-write
   boundaries, not in lieu of recovery between physical selector writes.
   Once the first selector is issued the mate and stop are one duty. *)
Module ActivationTicket.
Definition resume (p : phase) (live : bool) :=
  match p with
  | Frozen => if live then Prepared else Fenced
  | Prepared => if live then FirstChoice else Fenced
  | FirstChoice => Choices
  | Choices => if live then Joined else Fenced
  | _ => Fenced
  end.
Theorem no_new_selection_after_revocation p : resume p false <> FirstChoice.
Proof. destruct p; discriminate. Qed.
Theorem start_requires_live p live : resume p live = Prepared -> live = true.
Proof. destruct p, live; cbn; congruence. Qed.
Theorem uncertain_selection_cannot_release live :
  may_spend_new_floor (resume (resume FirstChoice live) false) = false.
Proof. reflexivity. Qed.
Print Assumptions no_new_selection_after_revocation.
Print Assumptions start_requires_live.
Print Assumptions uncertain_selection_cannot_release.
End ActivationTicket.

(* Before the first selector, the candidate cannot look like the start
   of an append in the successor. This test never grants a write cursor. *)
Definition foreign_stop (epoch observed : nat) := negb (Nat.eqb epoch observed).
Theorem reject_preexisting_record epoch : foreign_stop epoch epoch = false.
Proof. unfold foreign_stop. rewrite Nat.eqb_refl. reflexivity. Qed.
Print Assumptions reject_preexisting_record.

(* Recovery can stop at an incomplete record without a zero header. Only
   a retaining fold, not a deletion or a prefix append, may admit that
   exact predecessor by replaying the complete, unclipped active window. *)
Module RecoveredStop.
Record observation := Observe { epoch : nat; offset : nat; sequence : nat;
                                header : nat; inventory : list nat }.
Inductive admit : observation -> observation -> Prop :=
| replay_exact e at_ n h rows : h <> 0 ->
    admit (Observe e at_ n h rows) (Observe e at_ n h rows).
Theorem same_stop old live : admit old live ->
  epoch live = epoch old /\ offset live = offset old /\ sequence live = sequence old /\
  header live = header old /\ inventory live = inventory old.
Proof. intro H. inversion H. repeat split. Qed.
Theorem no_new_record old live : offset old <> offset live -> ~ admit old live.
Proof. intros H A. inversion A. congruence. Qed.
Theorem no_replacement old live : header old <> header live -> ~ admit old live.
Proof. intros H A. inversion A. congruence. Qed.
End RecoveredStop.

(* Scheduling is distinct from publication. A drain announces interest
   first, then observes the maintenance lease under the Pool lock. Its
   wait owns no lock needed by the join. Sibling drains can overlap. *)
Module CarrierDrain.
Record state := S { drains : nat; lease : bool }.
Inductive edge : state -> state -> Prop :=
| start : edge (S 0 false) (S 0 true)
| joined n : edge (S n true) (S n false)
| announce n b : edge (S n b) (S (Datatypes.S n) b)
| release n b : edge (S (Datatypes.S n) b) (S n b).
Theorem drain_excludes_restart n after :
  edge (S (Datatypes.S n) false) after -> lease after = false.
Proof. intro H. inversion H; reflexivity. Qed.
Theorem outstanding_can_join n : edge (S (Datatypes.S n) true) (S (Datatypes.S n) false).
Proof. constructor. Qed.
Theorem sibling_stays_protected n after :
  edge (S (Datatypes.S (Datatypes.S n)) false) after -> drains after <> 0.
Proof. intro H. inversion H; discriminate. Qed.
End CarrierDrain.
