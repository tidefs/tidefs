(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
From Stdlib Require Import Arith Lia.

(* One exact append reservation and its completion slot. Ticket validation,
   terminal provider release, and recovery's proof of allocator eligibility
   are inputs. Neither a cancellation result nor reply loss supplies them. *)
Inductive state := Reserved | Posted (live : bool) | Terminal (installable : bool)
  | Quarantined | Installed | Available.

Definition abandon s :=
  match s with
  | Posted _ => Posted false
  | Terminal _ => Terminal false
  | _ => s
  end.

Definition completion s same_ticket provider_released exact_write :=
  match s with
  | Posted live =>
      if same_ticket && provider_released then Terminal (live && exact_write) else s
  | _ => s
  end.

Definition collect s (same_ticket owner_current : bool) :=
  match s with
  | Terminal installable =>
      if same_ticket then
        if owner_current && installable then Installed else Quarantined
      else s
  | _ => s
  end.

(* A reservation can be returned directly only if nothing was submitted.
   Installed bytes leave this protocol for ordinary retirement. *)
Definition withdraw_unposted s proved_unsent :=
  match s with
  | Reserved => if proved_unsent : bool then Available else s
  | _ => s
  end.

Definition resolve s reusable :=
  match s with
  | Quarantined => if reusable : bool then Available else s
  | _ => s
  end.

Definition needs_completion_slot s :=
  match s with Reserved | Posted _ | Terminal _ => true | _ => false end.

Theorem abandon_and_nonterminal_completion_keep_the_slot live same exact :
  let stopped := abandon (Posted live) in
  let pending := completion stopped same false exact in
  pending = Posted false /\ needs_completion_slot pending = true /\
  collect pending true true = pending.
Proof. destruct same; repeat split; reflexivity. Qed.

Theorem wrong_completion_cannot_advance live released exact :
  completion (Posted live) false released exact = Posted live.
Proof. reflexivity. Qed.

Theorem terminal_alone_does_not_return_the_range_or_slot live exact :
  let pending := completion (Posted live) true true exact in
  needs_completion_slot pending = true /\
  collect pending false true = pending /\ resolve pending true = pending.
Proof. destruct live, exact; repeat split; reflexivity. Qed.

Theorem cancelled_write_drains_to_quarantine live exact current :
  collect (completion (abandon (Posted live)) true true exact) true current = Quarantined.
Proof. destruct current; reflexivity. Qed.

Theorem failed_write_drains_to_quarantine live current :
  collect (completion (Posted live) true true false) true current = Quarantined.
Proof. destruct live, current; reflexivity. Qed.

Theorem install_requires_exact_live_terminal_result live same released exact current :
  collect (completion (Posted live) same released exact) same current = Installed ->
  live = true /\ same = true /\ released = true /\ exact = true /\ current = true.
Proof. destruct live, same, released, exact, current; simpl; intuition discriminate. Qed.

Theorem quarantine_releases_slot_without_releasing_range :
  needs_completion_slot Quarantined = false /\ resolve Quarantined false = Quarantined /\
  resolve Quarantined true = Available.
Proof. repeat split; reflexivity. Qed.

Theorem only_a_proved_unposted_reservation_can_withdraw s unsent :
  s <> Available -> withdraw_unposted s unsent = Available ->
  s = Reserved /\ unsent = true.
Proof. destruct s, unsent; simpl; intuition discriminate. Qed.

Print Assumptions abandon_and_nonterminal_completion_keep_the_slot.
Print Assumptions wrong_completion_cannot_advance.
Print Assumptions terminal_alone_does_not_return_the_range_or_slot.
Print Assumptions cancelled_write_drains_to_quarantine.
Print Assumptions failed_write_drains_to_quarantine.
Print Assumptions install_requires_exact_live_terminal_result.
Print Assumptions quarantine_releases_slot_without_releasing_range.
Print Assumptions only_a_proved_unposted_reservation_can_withdraw.

(* Cold admission has already resolved selector evidence into one case.
   A completed call or a missing reply does not supply this observation. *)
Inductive selected_attempt := Predecessor | InstalledAttempt | Unresolved.
Inductive pair_custody := FreshPair | ReusedPair | UnverifiedPair.

Definition may_retire_abandoned selected pair terminal window_closed exact_birth reachable :=
  match selected, pair with
  | Predecessor, FreshPair => terminal && window_closed && exact_birth && negb reachable
  | _, _ => false
  end.

Theorem abandoned_retirement_requires_old_selection_and_exact_new_pair
    selected pair terminal window_closed exact_birth reachable :
  may_retire_abandoned selected pair terminal window_closed exact_birth reachable = true ->
  selected = Predecessor /\ pair = FreshPair /\ terminal = true /\
  window_closed = true /\ exact_birth = true /\ reachable = false.
Proof.
  destruct selected, pair, terminal, window_closed, exact_birth, reachable;
    simpl; intuition discriminate.
Qed.

Definition may_clear_attempt selected terminal retirement_durable transfer_verified :=
  terminal &&
    match selected with
    | Predecessor => retirement_durable
    | InstalledAttempt => transfer_verified
    | Unresolved => false
    end.

Theorem inventory_clear_requires_terminal_transfer_or_retirement
    selected terminal retired transferred :
  may_clear_attempt selected terminal retired transferred = true ->
  terminal = true /\
    ((selected = Predecessor /\ retired = true) \/
     (selected = InstalledAttempt /\ transferred = true)).
Proof. destruct selected, terminal, retired, transferred; simpl; intuition discriminate. Qed.

Print Assumptions abandoned_retirement_requires_old_selection_and_exact_new_pair.
Print Assumptions inventory_clear_requires_terminal_transfer_or_retirement.

(* Prefix replay can recover the predecessor even when the next frame is
   torn. A writable rebake needs a separate, complete zero stop read. *)
Definition admits_rebake_stop prefix_recovered complete_stop zero_stop :=
  prefix_recovered && complete_stop && zero_stop.

Theorem recovered_prefix_alone_cannot_admit_rebake complete_stop zero_stop :
  admits_rebake_stop true complete_stop zero_stop = true ->
  complete_stop = true /\ zero_stop = true.
Proof. destruct complete_stop, zero_stop; simpl; intuition discriminate. Qed.

Print Assumptions recovered_prefix_alone_cannot_admit_rebake.

(* This gate uses only a positive observation from replay. False does not
   prove that a damaged or incomplete prefix contained no inventory. *)
Definition admits_open_by_inventory writable visible :=
  negb (writable && visible).

Theorem visible_inventory_refuses_write_open :
  admits_open_by_inventory true true = false.
Proof. reflexivity. Qed.

Theorem inventory_presence_does_not_block_read_only visible :
  admits_open_by_inventory false visible = true.
Proof. reflexivity. Qed.

Print Assumptions visible_inventory_refuses_write_open.
Print Assumptions inventory_presence_does_not_block_read_only.

(* Durable crash prefixes for a guarded member. Reaching a state here
   assumes the preceding write was checked after its durability barrier.
   A torn sector is represented separately from a replay-hidden key. *)
Inductive guard_prefix :=
  | BeforeHold | PreparingDurable | InventoryDurable | ArmedDurable | Staged
  | TerminalDurable | InventoryCleared | ClearDurable | GuardUnreadable.

Definition guarded_ordinary_open cut visible :=
  match cut with
  | BeforeHold | ClearDurable => negb visible
  | _ => false
  end.

Theorem hidden_inventory_cannot_admit_a_guarded_writer cut :
  cut <> BeforeHold -> cut <> ClearDurable ->
  guarded_ordinary_open cut false = false.
Proof. destruct cut; simpl; intuition. Qed.

Theorem even_cleared_inventory_waits_for_durable_guard_clear :
  guarded_ordinary_open InventoryCleared false = false /\
  guarded_ordinary_open ClearDurable false = true.
Proof. split; reflexivity. Qed.

Definition may_post_guarded_stage armed_durable inventory_matches ceiling_checked :=
  armed_durable && inventory_matches && ceiling_checked.

Definition may_publish_guard_clear selected terminal retired transferred
    inventory_cleared terminal_record_matches :=
  may_clear_attempt selected terminal retired transferred &&
    inventory_cleared && terminal_record_matches.

Definition may_clear_unarmed cut predecessor_checked ceiling_settled
    inventory_resolved terminal_record_matches :=
  match cut with
  | PreparingDurable | InventoryDurable =>
      predecessor_checked && ceiling_settled &&
      inventory_resolved && terminal_record_matches
  | _ => false
  end.

Theorem no_guarded_stage_without_durable_arm inventory_matches ceiling_checked :
  may_post_guarded_stage false inventory_matches ceiling_checked = false.
Proof. reflexivity. Qed.

Theorem only_preparing_cuts_can_use_pre_stage_clear cut p c i t :
  may_clear_unarmed cut p c i t = true ->
  cut = PreparingDurable \/ cut = InventoryDurable.
Proof. destruct cut; simpl; intuition discriminate. Qed.

Theorem guard_clear_requires_cleared_inventory_and_exact_terminal_evidence
    selected terminal retired transferred inventory_cleared terminal_record_matches :
  may_publish_guard_clear selected terminal retired transferred
    inventory_cleared terminal_record_matches = true ->
  may_clear_attempt selected terminal retired transferred = true /\
    inventory_cleared = true /\ terminal_record_matches = true.
Proof.
  unfold may_publish_guard_clear.
  destruct (may_clear_attempt selected terminal retired transferred),
    inventory_cleared, terminal_record_matches; simpl; intuition discriminate.
Qed.

Print Assumptions hidden_inventory_cannot_admit_a_guarded_writer.
Print Assumptions even_cleared_inventory_waits_for_durable_guard_clear.
Print Assumptions no_guarded_stage_without_durable_arm.
Print Assumptions only_preparing_cuts_can_use_pre_stage_clear.
Print Assumptions guard_clear_requires_cleared_inventory_and_exact_terminal_evidence.

(* Arithmetic only: the production parser still has to check all carrier
   offsets and sizes before constructing this geometry. *)
Definition guarded_end capacity label_bytes guard_bytes :=
  capacity - label_bytes - guard_bytes.

Theorem guarded_geometry_keeps_the_log_guard_and_label_disjoint
    capacity label_bytes guard_bytes minimum_data_end :
  0 < label_bytes -> 0 < guard_bytes ->
  minimum_data_end + guard_bytes + label_bytes <= capacity ->
  minimum_data_end <= guarded_end capacity label_bytes guard_bytes /\
  guarded_end capacity label_bytes guard_bytes + guard_bytes =
    capacity - label_bytes /\
  capacity - label_bytes < capacity.
Proof. unfold guarded_end; lia. Qed.

Definition fits_guarded_log first data_end start len :=
  first <= start /\ start + len <= data_end.

Theorem guarded_log_accepts_an_exact_fit_but_not_one_more_byte
    first data_end start len :
  first <= start -> start + len = data_end ->
  fits_guarded_log first data_end start len /\
  ~ fits_guarded_log first data_end start (S len).
Proof. unfold fits_guarded_log; lia. Qed.

Print Assumptions guarded_geometry_keeps_the_log_guard_and_label_disjoint.
Print Assumptions guarded_log_accepts_an_exact_fit_but_not_one_more_byte.
