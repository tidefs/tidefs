(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One host lane slot. The lane and slot number route an event to this
   machine; the ticket identifies a use of the slot, not a file descriptor. *)
Record ticket := Ticket { pool : nat; owner : nat; generation : nat }.
Definition same_ticket (a b : ticket) : bool :=
  (pool a =? pool b) && (owner a =? owner b) && (generation a =? generation b).

Lemma same_ticket_exact a b : same_ticket a b = true <-> a = b.
Proof.
  destruct a, b. unfold same_ticket. cbn. rewrite !andb_true_iff, !Nat.eqb_eq.
  split; [intros [[-> ->] ->]; reflexivity | intros [= -> -> ->]; auto].
Qed.

Inductive slot :=
  | Free (next : nat)
  | InFlight (k : ticket) (live : bool)
  | Ready (k : ticket) (live : bool).

(* Admission reserves both execution and completion storage in this slot.
   Applications are not allowed to supply the slot's generation. *)
Definition admit s p o (registered : bool) :=
  if registered then
    match s with
    | Free next => InFlight (Ticket p o next) true
    | _ => s
    end
  else s.

Definition alive_after_stop k live p o :=
  live && negb ((pool k =? p) && (owner k =? o)).

Definition stop s p o :=
  match s with
  | InFlight k live => InFlight k (alive_after_stop k live p o)
  | Ready k live => Ready k (alive_after_stop k live p o)
  | _ => s
  end.

(* Terminal is supplied by the backend with positive evidence that no
   provider still owns the buffers or can write to them. Cancellation
   acceptance and loss of the owner do not supply that evidence. *)
Definition finish s received terminal :=
  match s with
  | InFlight k live =>
      if same_ticket k received && terminal then Ready k live else s
  | _ => s
  end.

(* Collect (or discard) the exact result; this is also the last use of the
   accounted completion storage. Live delivery is not a storage ack. *)
Definition collect s requested : slot * bool :=
  match s with
  | Ready k live =>
      if same_ticket k requested then (Free (S (generation k)), live) else (s, false)
  | _ => (s, false)
  end.

Theorem stopping_owner_keeps_its_inflight_slot k live :
  stop (InFlight k live) (pool k) (owner k) = InFlight k false.
Proof. simpl. unfold alive_after_stop. rewrite !Nat.eqb_refl. now destruct live. Qed.

Theorem stopping_one_pool_keeps_another_pool_live k live p o :
  pool k <> p -> stop (InFlight k live) p o = InFlight k live.
Proof.
  intros Different. cbn [stop]. unfold alive_after_stop.
  apply Nat.eqb_neq in Different. rewrite Different. now destruct live.
Qed.

Theorem an_unregistered_owner_cannot_take_a_slot s p o :
  admit s p o false = s.
Proof. reflexivity. Qed.

Theorem a_pending_result_keeps_its_slot k live p o registered :
  admit (Ready k live) p o registered = Ready k live.
Proof. now destruct registered. Qed.

Theorem owner_loss_and_cancel_do_not_reclaim_an_inflight_slot k live p o received :
  collect (finish (stop (InFlight k live) p o) received false) received =
  (stop (InFlight k live) p o, false).
Proof. cbn [stop finish]. now rewrite andb_false_r. Qed.

Theorem completion_requires_the_exact_ticket_and_terminal k live received terminal :
  finish (InFlight k live) received terminal = Ready k live ->
  received = k /\ terminal = true.
Proof.
  simpl. destruct (same_ticket k received && terminal) eqn:E; [|discriminate].
  intros _. apply andb_true_iff in E as [K T]. apply same_ticket_exact in K. auto.
Qed.

Theorem a_live_owner_can_collect_its_exact_drained_result k :
  collect (finish (InFlight k true) k true) k = (Free (S (generation k)), true).
Proof.
  assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  unfold finish. rewrite E. cbn [andb collect]. now rewrite E.
Qed.

Theorem a_ready_reply_can_be_discarded_after_owner_loss k live :
  collect (stop (Ready k live) (pool k) (owner k)) k = (Free (S (generation k)), false).
Proof.
  cbn [stop collect]. unfold alive_after_stop. rewrite !Nat.eqb_refl.
  replace (same_ticket k k) with true by (symmetry; now apply same_ticket_exact).
  now destruct live.
Qed.

Theorem a_dead_owner_gets_no_reply_after_drain k live :
  collect (finish (stop (InFlight k live) (pool k) (owner k)) k true) k =
  (Free (S (generation k)), false).
Proof.
  rewrite stopping_owner_keeps_its_inflight_slot.
  assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  unfold finish. rewrite E. cbn [andb collect]. now rewrite E.
Qed.

Theorem a_new_owner_never_gets_a_reply_for_the_previous_owner p old new gen s :
  old <> new ->
  collect (Ready (Ticket p old gen) s) (Ticket p new gen) =
  (Ready (Ticket p old gen) s, false).
Proof.
  intros Different. simpl.
  destruct (same_ticket (Ticket p old gen) (Ticket p new gen)) eqn:E;
    [apply same_ticket_exact in E; apply (f_equal owner) in E; contradiction | reflexivity].
Qed.

Theorem a_late_result_cannot_complete_or_release_the_reused_slot k p o :
  let new := Ticket p o (S (generation k)) in
  let reused := admit (fst (collect (Ready k false) k)) p o true in
  finish reused k true = InFlight new true /\
  collect (Ready new true) k = (Ready new true, false).
Proof.
  cbn zeta. cbn [collect].
  replace (same_ticket k k) with true by (symmetry; now apply same_ticket_exact).
  cbn [fst admit finish].
  destruct (same_ticket (Ticket p o (S (generation k))) k) eqn:E;
    [apply same_ticket_exact in E; apply (f_equal generation) in E; simpl in E; lia | split; reflexivity].
Qed.
