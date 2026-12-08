(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import HostExecutorCompletion.

(* One host lane, with two independently backed Pool reservations and a
   control reservation. A charge covers the whole lifetime of one request,
   including its result slot and worst-case resident bytes. *)
Record charge := Charge { slots : nat; bytes : nat }.
Definition plus_charge x y := Charge (slots x + slots y) (bytes x + bytes y).
Definition within used cap := slots used <= slots cap /\ bytes used <= bytes cap.
Definition fits used cap := (slots used <=? slots cap) && (bytes used <=? bytes cap).
Lemma fits_within used cap : fits used cap = true <-> within used cap.
Proof. unfold fits, within. now rewrite andb_true_iff, !Nat.leb_le. Qed.

Record lane := Lane { first : charge; second : charge; control : charge }.
Inductive reservation := First | Second | Control.
Definition row l r :=
  match r with First => first l | Second => second l | Control => control l end.
Definition set_row l r x :=
  match r with
  | First => Lane x (second l) (control l)
  | Second => Lane (first l) x (control l)
  | Control => Lane (first l) (second l) x
  end.
Definition total l := plus_charge (plus_charge (first l) (second l)) (control l).
Definition valid used cap := forall r, within (row used r) (row cap r).

(* Dispatch supplies the authorized reservation. Pool data cannot select
   Control. A transition charges both dimensions or changes neither. *)
Definition reserve used cap r n : option lane :=
  let next := plus_charge (row used r) (Charge 1 n) in
  if fits next (row cap r) then Some (set_row used r next) else None.
Definition submit used cap r n :=
  match reserve used cap r n with Some next => next | None => used end.

Theorem admission_does_not_spend_another_reservation used cap r other n :
  r <> other -> row (submit used cap r n) other = row used other.
Proof.
  intros Distinct. unfold submit, reserve.
  destruct (fits (plus_charge (row used r) (Charge 1 n)) (row cap r)); [|reflexivity].
  destruct r, other; simpl in *; congruence.
Qed.

Theorem submission_preserves_limits used cap r n :
  valid used cap -> valid (submit used cap r n) cap.
Proof.
  intros Bound checked. unfold submit, reserve.
  destruct (fits (plus_charge (row used r) (Charge 1 n)) (row cap r)) eqn:E; [|apply Bound].
  apply fits_within in E. specialize (Bound checked).
  destruct r, checked; cbn in *; assumption.
Qed.

Theorem backed_reservations_bound_host_usage used cap host :
  valid used cap -> within (total cap) host -> within (total used) host.
Proof.
  intros H Host. pose proof (H First) as A. pose proof (H Second) as B.
  pose proof (H Control) as C. unfold within, total in *; cbn in *; lia.
Qed.

Theorem a_full_first_pool_does_not_block_second_admission used cap n :
  within (plus_charge (second used) (Charge 1 n)) (second cap) ->
  reserve used cap Second n =
  Some (Lane (first used) (plus_charge (second used) (Charge 1 n)) (control used)).
Proof.
  intros Room. apply fits_within in Room. unfold reserve. cbn [row]. now rewrite Room.
Qed.

Theorem full_data_reservations_do_not_block_control used cap n :
  within (plus_charge (control used) (Charge 1 n)) (control cap) ->
  reserve used cap Control n =
  Some (Lane (first used) (second used) (plus_charge (control used) (Charge 1 n))).
Proof.
  intros Room. apply fits_within in Room. unfold reserve. cbn [row]. now rewrite Room.
Qed.

(* Completion changes the occupied slot in place. It leaves the entire
   charge outstanding until the exact result has been consumed/discarded. *)
Definition complete (used : lane) s k terminal := (used, finish s k terminal).

Theorem completion_needs_no_admission_credit used k live :
  complete used (InFlight k live) k true = (used, Ready k live).
Proof. unfold complete, finish. assert (E : same_ticket k k = true) by now apply same_ticket_exact. now rewrite E. Qed.

Example two_free_slots_do_not_make_room_for_too_many_bytes :
  reserve (Lane (Charge 0 0) (Charge 0 0) (Charge 0 0))
          (Lane (Charge 2 4) (Charge 2 4) (Charge 1 4)) First 5 = None.
Proof. reflexivity. Qed.

(* The trusted slot record, not the result message, supplies the reservation
   and charge. Only collection of that slot's exact result can return it. *)
Definition minus_charge x y := Charge (slots x - slots y) (bytes x - bytes y).
Lemma subtract_added_charge x y : minus_charge (plus_charge x y) y = x.
Proof. destruct x, y. unfold minus_charge, plus_charge. cbn. f_equal; lia. Qed.

Definition settle used r n s k :=
  let '(next, reply) := collect s k in
  match s, next with
  | Ready _ _, Free _ =>
      let held := Charge 1 n in
      if fits held (row used r) then
        (set_row used r (minus_charge (row used r) held), next, reply)
      else (used, s, false)
  | _, _ => (used, next, reply)
  end.

Theorem stalled_work_keeps_its_charge used r n k live received :
  settle used r n (InFlight k live) received = (used, InFlight k live, false).
Proof. reflexivity. Qed.

Theorem stale_collection_credit_is_unchanged used r n k live received :
  received <> k ->
  settle used r n (Ready k live) received = (used, Ready k live, false).
Proof.
  intros Different. unfold settle, collect.
  destruct (same_ticket k received) eqn:E; [apply same_ticket_exact in E; congruence | reflexivity].
Qed.

Theorem collection_does_not_refund_another_reservation used r other n s k next final reply :
  r <> other -> settle used r n s k = (next, final, reply) ->
  row next other = row used other.
Proof.
  intros Different Result. unfold settle in Result.
  destruct (collect s k) as [after returned].
  destruct s, after; try (injection Result as <- _ _; reflexivity).
  destruct (fits (Charge 1 n) (row used r));
    injection Result as <- _ _; [|reflexivity].
  destruct r, other; simpl in *; congruence.
Qed.

Theorem collection_preserves_limits used cap r n s k next final reply :
  valid used cap -> settle used r n s k = (next, final, reply) -> valid next cap.
Proof.
  intros Bound Result checked. unfold settle in Result.
  destruct (collect s k) as [after returned].
  destruct s, after; try (injection Result as <- _ _; apply Bound).
  destruct (fits (Charge 1 n) (row used r)) eqn:E;
    injection Result as <- _ _; [|apply Bound].
  specialize (Bound checked). destruct r, checked;
    unfold within in *; cbn in *; lia.
Qed.

Theorem exact_collection_restores_the_original_reservation used cap r n next k live :
  reserve used cap r n = Some next ->
  settle next r n (Ready k live) k = (used, Free (S (generation k)), live).
Proof.
  unfold reserve. destruct (fits (plus_charge (row used r) (Charge 1 n)) (row cap r)); [|discriminate].
  intros [= <-]. unfold settle, collect.
  assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  rewrite E.
  destruct r, used; cbn [row set_row first second control];
    match goal with
    | |- (if fits ?a ?b then _ else _) = _ =>
        assert (F : fits a b = true) by (apply fits_within; unfold within; cbn; lia);
        now rewrite F, subtract_added_charge
    end.
Qed.

(* Pool A's owner has stopped before terminal release. Pool B's result
   completes while every reservation is full, then returns only B's charge. *)
Example a_stalled_pool_does_not_consume_the_live_pools_completion :
  let a := Ticket 1 1 0 in
  let b := Ticket 2 1 0 in
  let cap := Lane (Charge 1 8) (Charge 1 8) (Charge 1 4) in
  let used := Lane (Charge 1 8) (Charge 0 0) (Charge 0 0) in
  let stopped := stop (InFlight a true) 1 1 in
  let full := submit (submit used cap Second 8) cap Control 4 in
  full = cap /\
  reserve full cap Second 0 = None /\
  complete full stopped a false = (full, InFlight a false) /\
  complete full (InFlight b true) b true = (full, Ready b true) /\
  settle full Second 8 (Ready b true) b =
    (Lane (Charge 1 8) (Charge 0 0) (Charge 1 4), Free 1, true).
Proof. repeat split; reflexivity. Qed.
