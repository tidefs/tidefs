(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool.

(* Adapter boundary for a bounded ordinary append: the kernel must hold
   the same whole member and exact predecessor. Existing storage models
   cover immutable graph edits and recovery of the receipt copies. These
   observations assume actual durable barriers and exact byte verification. *)
Record authority := {
  live_owner : bool;
  held_writer : bool;
  exact_predecessor : bool;
  reserved_credit : bool;
}.

Definition may_stage a := live_owner a && held_writer a &&
  exact_predecessor a && reserved_credit a.

Inductive media_result := Failed | Confirmed.
Inductive outcome := Unchanged | ReopenRequired | Acknowledged.

Definition may_select a prepared :=
  may_stage a && match prepared with Confirmed => true | Failed => false end.

Definition finish a prepared selected :=
  if may_stage a then
    match prepared, selected with
    | Confirmed, Confirmed => Acknowledged
    | _, _ => ReopenRequired
    end
  else Unchanged.

Theorem no_staging_without_held_exact_authority a : may_stage a = true ->
  live_owner a = true /\ held_writer a = true /\
  exact_predecessor a = true /\ reserved_credit a = true.
Proof. destruct a as [[] [] [] []]; cbn; intuition discriminate. Qed.

Theorem unconfirmed_dependencies_cannot_select a : may_select a Failed = false.
Proof. unfold may_select. now destruct (may_stage a). Qed.

Theorem successful_flush_requires_both_barriers a prepared selected :
  finish a prepared selected = Acknowledged ->
  may_stage a = true /\ prepared = Confirmed /\ selected = Confirmed.
Proof. unfold finish. destruct (may_stage a), prepared, selected; intuition discriminate. Qed.

Theorem failure_after_start_requires_reopen a prepared selected :
  may_stage a = true -> (prepared = Failed \/ selected = Failed) ->
  finish a prepared selected = ReopenRequired.
Proof. unfold finish. intros -> [-> | ->]; [reflexivity | now destruct prepared]. Qed.

(* The independently verified generation burn must finish before the append.
   A failed or not-yet-verified burn never conveys stage or select authority. *)
Definition may_append a burn :=
  may_stage a && match burn with Confirmed => true | Failed => false end.

Definition finish_with_burn a burn prepared selected :=
  if may_stage a then
    match burn with
    | Failed => ReopenRequired
    | Confirmed => finish a prepared selected
    end
  else Unchanged.

Theorem unconfirmed_generation_burn_cannot_append a :
  may_append a Failed = false.
Proof. unfold may_append. now destruct (may_stage a). Qed.

Theorem successful_write_requires_generation_burn_and_publication a burn p s :
  finish_with_burn a burn p s = Acknowledged ->
  may_append a burn = true /\ burn = Confirmed /\ p = Confirmed /\ s = Confirmed.
Proof. unfold finish_with_burn, may_append, finish.
  destruct (may_stage a), burn, p, s; intuition discriminate. Qed.

Theorem failed_generation_burn_fences_the_owner a : may_stage a = true ->
  finish_with_burn a Failed Failed Failed = ReopenRequired.
Proof. unfold finish_with_burn. now intros ->. Qed.

Definition fence a := {| live_owner := false; held_writer := held_writer a;
  exact_predecessor := exact_predecessor a; reserved_credit := reserved_credit a |}.

Theorem fenced_owner_cannot_publish_again a prepared selected :
  finish (fence a) prepared selected = Unchanged.
Proof. reflexivity. Qed.

(* The detached canonical turn never hands the next phase to the host
   until the owner rejoins the prior completion under the same ticket.
   A dropped or failed attempt cannot be redescribed as serial refusal. *)
Inductive checkpoint_turn := BeforeEffect | Preparing | Selecting | Joined | Fenced.

Definition checkpoint_step state ticket matched :=
  match state with
  | Preparing => if ticket && matched then Selecting else Fenced
  | Selecting => if ticket && matched then Joined else Fenced
  | other => other
  end.

Definition serial_allowed state :=
  match state with BeforeEffect => true | _ => false end.

Theorem detached_canonical_join_requires_both_observations a b c d :
  checkpoint_step (checkpoint_step Preparing a b) c d = Joined ->
  a = true /\ b = true /\ c = true /\ d = true.
Proof. destruct a,b,c,d; simpl; intuition discriminate. Qed.

Theorem detached_canonical_attempt_never_falls_back a b c d :
  serial_allowed (checkpoint_step (checkpoint_step Preparing a b) c d) = false.
Proof. now destruct a,b,c,d. Qed.

Definition live_checkpoint_ticket (held custody same_serial : bool) :=
  held && custody && same_serial.

Theorem new_turn_cannot_join_old_canonical_checkpoint held custody matched :
  checkpoint_step Selecting (live_checkpoint_ticket held custody false) matched = Fenced.
Proof. now destruct held,custody. Qed.

(* In memory the selected head and sparse read view move together only after
   all three confirmations. [edit] returns one page; the old view remains the
   source for all other addresses. The carrier binds [next] to the exact
   selector about to be written, not merely to a later epoch. *)
From Coq Require Import Arith.PeanoNat.
Record local_view := {
  head : nat;
  page_at : nat -> nat;
  needs_reopen : bool;
}.

Definition update_view (state : local_view) (next block value : nat) observed :=
  if needs_reopen state then state else
  match observed with
  | Unchanged => state
  | ReopenRequired => {| head := head state; page_at := page_at state;
                         needs_reopen := true |}
  | Acknowledged => {| head := next;
      page_at := fun address => if Nat.eqb address block then value else page_at state address;
      needs_reopen := false |}
  end.

Theorem next_write_starts_from_selected_head s next block value :
  needs_reopen s = false ->
  head (update_view s next block value Acknowledged) = next.
Proof. unfold update_view. now intros ->. Qed.

Theorem second_write_retains_earlier_page s first second x y v w :
  needs_reopen s = false -> x <> y ->
  page_at (update_view (update_view s first x v Acknowledged) second y w Acknowledged) x = v.
Proof.
  unfold update_view. intros -> different. cbn.
  apply Nat.eqb_neq in different. now rewrite different, Nat.eqb_refl.
Qed.

Theorem second_write_replaces_same_page s first second block v w :
  needs_reopen s = false ->
  page_at (update_view (update_view s first block v Acknowledged) second block w Acknowledged) block = w.
Proof. unfold update_view. intros ->. cbn. now rewrite Nat.eqb_refl. Qed.

Theorem failed_successor_keeps_prior_view_fenced s next block value :
  needs_reopen s = false ->
  let failed := update_view s next block value ReopenRequired in
  head failed = head s /\ page_at failed = page_at s /\ needs_reopen failed = true /\
  update_view failed next block value Acknowledged = failed.
Proof. unfold update_view. now intros ->. Qed.

Print Assumptions no_staging_without_held_exact_authority.
Print Assumptions unconfirmed_dependencies_cannot_select.
Print Assumptions successful_flush_requires_both_barriers.
Print Assumptions failure_after_start_requires_reopen.
Print Assumptions fenced_owner_cannot_publish_again.
Print Assumptions unconfirmed_generation_burn_cannot_append.
Print Assumptions successful_write_requires_generation_burn_and_publication.
Print Assumptions failed_generation_burn_fences_the_owner.
Print Assumptions next_write_starts_from_selected_head.
Print Assumptions second_write_retains_earlier_page.
Print Assumptions second_write_replaces_same_page.
Print Assumptions failed_successor_keeps_prior_view_fenced.
