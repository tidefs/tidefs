(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.
Require Import HostExecutorCompletion HostExecutorLaneBudget.

(* One funded Pool row in a host lane. A broker restart does not recreate
   the row as Vacant. The logical generation identifies the whole grant;
   each offer also has its own slot and use generation. *)
Inductive grant_row :=
  | Vacant (next : nat)
  | Serving (k : ticket)
  | Fenced (k : ticket).

Definition start_row row pool owner authenticated backed :=
  match row with
  | Vacant next =>
      if authenticated && backed then Serving (Ticket pool owner next) else row
  | _ => row
  end.

Definition stop_row row expected :=
  match row with
  | Serving k => if same_ticket k expected then Fenced k else row
  | _ => row
  end.

Definition can_stage row expected :=
  match row with Serving k => same_ticket k expected | _ => false end.

(* Exact positive evidence from the owner, transport and provider. The
   transport field includes unread rights on queued or accepted sockets,
   not just an empty worker table. Custody and any retained results must
   be known released too. See the separate per-offer completion model. *)
Record drain := Drain {
  producer_stopped : bool;
  queued_files_released : bool;
  providers_terminal : bool;
  custody_and_results_released : bool;
}.

Definition retire_row row expected evidence :=
  match row with
  | Fenced k =>
      if same_ticket k expected && producer_stopped evidence &&
         queued_files_released evidence && providers_terminal evidence &&
         custody_and_results_released evidence
      then Vacant (S (generation k)) else row
  | _ => row
  end.

(* The host funds the fixed row even when idle. Overlapping owners cannot
   be charged against the same row. This is not a host RSS statement. *)
Definition owner_charge row cap :=
  match row with Vacant _ => Charge 0 0 | _ => cap end.

Theorem one_grant_cannot_overspend_its_fixed_row row cap :
  within (owner_charge row cap) cap.
Proof. destruct row; unfold within; cbn; auto with arith. Qed.

Theorem no_start_without_a_backed_reservation row p o auth :
  start_row row p o auth false = row.
Proof. unfold start_row. destruct row, auth; reflexivity. Qed.

Theorem stop_fences_staging_without_refunding_row k cap :
  let after := stop_row (Serving k) k in
  (forall attempt, can_stage after attempt = false) /\ owner_charge after cap = cap.
Proof.
  cbn [stop_row]. assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  now rewrite E.
Qed.

Theorem no_read_of_the_offer_is_needed_to_keep_it_charged k live providers retained p o cap :
  let row := Fenced k in
  let after := retire_row row k (Drain live false providers retained) in
  after = row /\ start_row after p o true true = row /\ owner_charge after cap = cap.
Proof.
  cbn [retire_row]. destruct (same_ticket k k), live; repeat split; reflexivity.
Qed.

Theorem queue_drain_alone_does_not_authorize_takeover k p o :
  let row := Fenced k in
  start_row (retire_row row k (Drain true true true false)) p o true true = row /\
  start_row (retire_row row k (Drain true true false true)) p o true true = row /\
  start_row (retire_row row k (Drain false true true true)) p o true true = row.
Proof. cbn [retire_row]. destruct (same_ticket k k); repeat split; reflexivity. Qed.

Theorem stale_drain_cannot_retire_a_fenced_row old current evidence :
  old <> current -> retire_row (Fenced current) old evidence = Fenced current.
Proof.
  intro Different. cbn [retire_row].
  destruct (same_ticket current old) eqn:E; [|reflexivity].
  apply same_ticket_exact in E. symmetry in E. contradiction.
Qed.

Theorem exact_drain_allows_one_fresh_start k new_owner :
  let evidence := Drain true true true true in
  let after := retire_row (Fenced k) k evidence in
  let fresh := Ticket (pool k) new_owner (S (generation k)) in
  start_row after (pool k) new_owner true true = Serving fresh /\
  can_stage (Serving fresh) k = false /\
  forall p o, start_row (Serving fresh) p o true true = Serving fresh.
Proof.
  cbn [retire_row]. assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  rewrite E. split; [reflexivity |]. split; [|reflexivity].
  cbn [can_stage].
  destruct (same_ticket (Ticket (pool k) new_owner (S (generation k))) k) eqn:T;
    [|reflexivity].
  apply same_ticket_exact in T.
  apply (f_equal generation) in T. cbn in T. now apply Nat.neq_succ_diag_l in T.
Qed.

(* Fixed rows are independent. Retiring the first neither takes the
   second's grant nor blocks the second from using it. *)
Theorem draining_one_pool_leaves_the_peer_charged_and_eligible k peer evidence own_cap peer_cap :
  let rows := (retire_row (Fenced k) k evidence, Serving peer) in
  can_stage (snd rows) peer = true /\ owner_charge (snd rows) peer_cap = peer_cap /\
  within (plus_charge (owner_charge (fst rows) own_cap) (owner_charge (snd rows) peer_cap))
         (plus_charge own_cap peer_cap).
Proof.
  cbn [fst snd can_stage]. split; [now apply same_ticket_exact |].
  split; [reflexivity |].
  pose proof (one_grant_cannot_overspend_its_fixed_row (retire_row (Fenced k) k evidence) own_cap)
    as [Jobs Bytes].
  unfold within. cbn [owner_charge plus_charge slots bytes].
  split; now apply Nat.add_le_mono_r.
Qed.

Print Assumptions one_grant_cannot_overspend_its_fixed_row.
Print Assumptions no_start_without_a_backed_reservation.
Print Assumptions stop_fences_staging_without_refunding_row.
Print Assumptions no_read_of_the_offer_is_needed_to_keep_it_charged.
Print Assumptions queue_drain_alone_does_not_authorize_takeover.
Print Assumptions stale_drain_cannot_retire_a_fenced_row.
Print Assumptions exact_drain_allows_one_fresh_start.
Print Assumptions draining_one_pool_leaves_the_peer_charged_and_eligible.
