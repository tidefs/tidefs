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

Module OptionalResize.

(* Fixed Pool and control limits are outside the surplus. The owner
   serializes each resize with admission and exact result collection. *)
Record surplus := Surplus { left_extra : charge; right_extra : charge }.
Definition surplus_total s := plus_charge (left_extra s) (right_extra s).

Record state := State {
  protected_limits : lane;
  charged : surplus;
  limits : surplus;
  incarnation : nat;
  revision : nat
}.

Definition resize host s owner quoted next : option state :=
  if (owner =? incarnation s) && (quoted =? revision s) &&
     fits (left_extra (charged s)) (left_extra next) &&
     fits (right_extra (charged s)) (right_extra next) &&
     fits (plus_charge (total (protected_limits s)) (surplus_total next)) host
  then Some (State (protected_limits s) (charged s) next (incarnation s) (S (revision s)))
  else None.

Theorem resize_preserves_fixed_and_live_charges host s owner quoted next after :
  resize host s owner quoted next = Some after ->
  protected_limits after = protected_limits s /\ charged after = charged s /\
  limits after = next /\ incarnation after = incarnation s /\
  revision after = S (revision s).
Proof.
  unfold resize. destruct (_ && _ && _ && _ && _); intros H; inversion H; auto.
Qed.

Theorem resize_preserves_both_dimensions_and_host_backing host s owner quoted next after :
  resize host s owner quoted next = Some after ->
  within (left_extra (charged after)) (left_extra (limits after)) /\
  within (right_extra (charged after)) (right_extra (limits after)) /\
  within (plus_charge (total (protected_limits after)) (surplus_total (limits after))) host.
Proof.
  unfold resize. destruct (_ && _ && _ && _ && _) eqn:E; [|discriminate].
  intros [= <-]. simpl. rewrite !andb_true_iff, !fits_within in E. tauto.
Qed.

Theorem stale_resize_refuses host s owner quoted next :
  owner <> incarnation s \/ quoted <> revision s ->
  resize host s owner quoted next = None.
Proof.
  intros [Old | Old]; apply Nat.eqb_neq in Old; unfold resize; rewrite Old;
    now repeat rewrite andb_false_r.
Qed.

Example a_held_result_blocks_a_shrink_in_either_dimension :
  let protected := Lane (Charge 1 4) (Charge 1 4) (Charge 1 2) in
  let old := Surplus (Charge 1 4) (Charge 0 0) in
  let next := Surplus (Charge 0 0) (Charge 1 4) in
  let empty := Surplus (Charge 0 0) (Charge 0 0) in
  let s := State protected old old 2 5 in
  let host := Charge 4 14 in
  resize host s 2 5 (Surplus (Charge 0 4) (Charge 1 0)) = None /\
  resize host s 2 5 (Surplus (Charge 1 3) (Charge 0 1)) = None /\
  resize host (State protected empty old 5 5) 2 5 next = None /\
  resize host (State protected empty old 2 5) 2 5 next = Some (State protected empty next 2 6).
Proof. repeat split; reflexivity. Qed.

Print Assumptions resize_preserves_fixed_and_live_charges.
Print Assumptions resize_preserves_both_dimensions_and_host_backing.
Print Assumptions stale_resize_refuses.
End OptionalResize.

(* One lane's virtual service account. Running work affects ranking but
   never the durable part of the virtual clock or any worker reservation. *)
Module RunningPrice.
Record account := Account { settled : nat; running : nat }.
Definition base floor a := Nat.max floor (settled a).
Definition price estimate floor a := base floor a + running a * estimate.
Definition start floor a := (base floor a, Account (base floor a) (S (running a))).
Definition finish a cost := Account (settled a + cost) (Nat.pred (running a)).

Theorem start_does_not_export_provisional_price floor a :
  fst (start floor a) = Nat.max floor (settled a).
Proof. reflexivity. Qed.

Theorem terminal_charges_exactly_once floor a cost :
  finish (snd (start floor a)) cost = Account (base floor a + cost) (running a).
Proof. reflexivity. Qed.

Theorem idle_account_cannot_start_below_floor estimate floor paid :
  floor <= price estimate floor (Account paid 0).
Proof. change (floor <= Nat.max floor paid + 0). rewrite Nat.add_0_r. apply Nat.le_max_l. Qed.

Theorem running_charge_is_bounded floor estimate slots a :
  running a <= slots -> price estimate floor a <= base floor a + slots * estimate.
Proof.
  intros Bound. unfold price. apply Nat.add_le_mono_l.
  apply Nat.mul_le_mono; lia.
Qed.

Definition choose_wide estimate floor wide peer :=
  match peer with
  | None => true
  | Some a => price estimate floor wide <=? price estimate floor a
  end.

Example held_wide_loses_to_ready_peer :
  choose_wide 34 0 (Account 0 1) (Some (Account 2 0)) = false.
Proof. reflexivity. Qed.

Theorem alone_keeps_width estimate floor wide :
  choose_wide estimate floor wide None = true.
Proof. reflexivity. Qed.
End RunningPrice.

Module RebalanceChain.
From Stdlib Require Import Arith Bool Lia.
Definition fits (size : nat) := (0 <? size) && (size <=? 8192).
Definition complete ready failed (staged required : nat) :=
  ready && negb failed && Nat.eqb staged required.
Theorem incomplete a b i j : i < j -> complete a b i j = false.
Proof.
  unfold complete. intros H. assert ((i =? j) = false) as E by (apply Nat.eqb_neq; lia).
  now rewrite E, andb_false_r.
Qed.
Theorem terminal a i j : complete a true i j = false.
Proof. unfold complete. simpl. now rewrite andb_false_r. Qed.
Theorem bounded n : fits n = true -> n <= 8192.
Proof. unfold fits. rewrite andb_true_iff, Nat.leb_le. tauto. Qed.
Print Assumptions incomplete.
Print Assumptions terminal.
Print Assumptions bounded.
End RebalanceChain.

Module InventoryReadback.
From Stdlib Require Import List Bool.
Import ListNotations.
Definition selectable (held synced controls : bool) (frames windows : list bool) :=
  held && synced && controls && forallb (fun b => b) (frames ++ windows).
Theorem bad_window h s c fs pre post :
  selectable h s c fs (pre ++ false :: post) = false.
Proof.
  unfold selectable. rewrite !forallb_app. simpl. now rewrite !andb_false_r.
Qed.
Theorem bad_copy h s c pre post ws :
  selectable h s c (pre ++ false :: post) ws = false.
Proof.
  unfold selectable. rewrite !forallb_app. simpl. rewrite andb_false_r. simpl. now rewrite andb_false_r.
Qed.
Theorem controls_still_required h s fs ws : selectable h s false fs ws = false.
Proof. unfold selectable. now rewrite andb_false_r. Qed.
Theorem sync_still_required h c fs ws : selectable h false c fs ws = false.
Proof. unfold selectable. now rewrite andb_false_r. Qed.
Print Assumptions bad_window.
Print Assumptions bad_copy.
Print Assumptions controls_still_required.
Print Assumptions sync_still_required.
End InventoryReadback.
