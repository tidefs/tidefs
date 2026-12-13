(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import ReclaimDebtFold.

(* Run the same accounting on rows and on conservative encoded bytes.
   Each pending admission counts in both limits until it either selects
   or gives back its grant. Freeze alone does not release replay credit. *)
Section ReplayBudget.
  Variable dataset_limit pool_limit : nat.

  Variable batch_limit : nat.

  Definition add_fits frozen active pending other incoming :=
    (active + pending + incoming <=? batch_limit) &&
    (frozen + active + pending + incoming <=? dataset_limit) &&
    (other + frozen + active + pending + incoming <=? pool_limit).

  Theorem add_respects_all_limits frozen active pending other incoming :
    add_fits frozen active pending other incoming = true ->
    active + pending + incoming <= batch_limit /\
    frozen + active + pending + incoming <= dataset_limit /\
    other + frozen + active + pending + incoming <= pool_limit.
  Proof. unfold add_fits; rewrite !andb_true_iff, !Nat.leb_le; intuition. Qed.

  Theorem pool_full_refuses_even_if_dataset_fits frozen active pending other incoming :
    pool_limit < other + frozen + active + pending + incoming ->
    add_fits frozen active pending other incoming = false.
  Proof. unfold add_fits. intros H. apply Nat.leb_gt in H. now rewrite H, andb_false_r. Qed.

  (* Freeze can open a fresh active batch; it releases neither the dataset
     nor Pool charges. Already granted additions still count. *)
  Definition replay_charge frozen active pending := frozen + active + pending.

  Theorem freeze_keeps_aggregate_charge active pending :
    replay_charge 0 active pending = replay_charge active 0 pending.
  Proof. unfold replay_charge; lia. Qed.

  Theorem granting_then_selecting_does_not_double_count frozen active pending extra :
    frozen + active + (pending + extra) = frozen + (active + extra) + pending.
  Proof. lia. Qed.
End ReplayBudget.

(* One admitted member window. The caller derives these numbers from the
   real placement and framing plan; this is not a Pool-global free count.
   The outgoing append must not spend already granted operations or the
   one protected step. After that step its cost was spent, not refunded. *)
Definition foreground_fits free held step cost := held + step + cost <=? free.

Theorem foreground_leaves_progress_credit free held step cost :
  foreground_fits free held step cost = true -> held + step <= free - cost.
Proof. unfold foreground_fits. rewrite Nat.leb_le. lia. Qed.

Theorem charged_step_preserves_held_credit free held step used :
  held + step <= free -> used <= step -> held <= free - used.
Proof. lia. Qed.

Theorem one_funded_step_need_not_fund_the_next held step :
  0 < step -> ~ (held + step <= (held + step) - step).
Proof. lia. Qed.

(* A member can promise work for the whole admitted batch by charging for
   the worst placement cost of folding each row alone, plus a freeze.
   Packing several rows into a turn may spend less, not more, than that
   charge. The carrier still has to witness the placement of these bytes. *)
Definition fold_escrow freeze per_row (needs_freeze : bool) rows :=
  (if needs_freeze then freeze else 0) + per_row * rows.

Theorem funded_freeze_leaves_all_fold_turns free held freeze per_row rows used :
  held + fold_escrow freeze per_row true rows <= free -> used <= freeze ->
  held + fold_escrow freeze per_row false rows <= free - used.
Proof. unfold fold_escrow. cbn. lia. Qed.

Theorem funded_prefix_keeps_suffix_credit free held freeze per_row prefix suffix active used :
  held + fold_escrow freeze per_row true active +
    fold_escrow freeze per_row false (prefix + suffix) <= free ->
  used <= per_row * prefix ->
  held + fold_escrow freeze per_row true active +
    fold_escrow freeze per_row false suffix <= free - used.
Proof. unfold fold_escrow. cbn. rewrite Nat.mul_add_distr_l. lia. Qed.

(* Once frozen, later admissions cannot increase this rank. A successful
   turn removes its exact nonempty prefix. Failure/cancellation is not a
   successful turn and does not decrement anything here. *)
Inductive SelectedTurn : nat -> nat -> Prop :=
| fold_nonempty_prefix prefix suffix :
    0 < prefix -> SelectedTurn (prefix + suffix) suffix.

Inductive SuccessfulTurns : nat -> nat -> nat -> Prop :=
| no_selected_turns count : SuccessfulTurns 0 count count
| more_selected_turns n old next final : SelectedTurn old next ->
    SuccessfulTurns n next final -> SuccessfulTurns (S n) old final.

Theorem selected_turn_reduces_frozen_rank old next :
  SelectedTurn old next -> next < old.
Proof. intros H; inversion H; lia. Qed.

Theorem installed_fold_is_a_selected_turn slots bytes cap live front next :
  InstallFold slots bytes cap live front next ->
  SelectedTurn (length (frozen live)) (length (frozen next)).
Proof.
  intros F; inversion F; subst; cbn. rewrite length_app.
  constructor. destruct front; [contradiction|cbn; lia].
Qed.

Theorem enough_successful_turns_clear_the_frozen_batch n old next :
  SuccessfulTurns n old next -> n <= old /\ (old <= n -> next = 0).
Proof.
  intros C; induction C.
  - lia.
  - pose proof (selected_turn_reduces_frozen_rank _ _ H); lia.
Qed.

(* Count hard allocation credit only after an independently verified reuse
   handoff. A failed or uncertain append is not a no-write refusal. *)
Inductive ResultKind := NoWrite | Selected | NeedsRecovery.

Definition release_replay outcome (folded : nat) :=
  match outcome with Selected => folded | _ => 0 end.

Theorem uncertain_fold_holds_replay_charge folded :
  release_replay NeedsRecovery folded = 0.
Proof. reflexivity. Qed.

(* One hard-bound coordinate (e.g. selected verification bytes). Count
   the complete successor, including metadata the turn itself displaces.
   A quoted decrease buys no admission until the Pool selects that root. *)
Definition admits_after_retirement outcome limit before removed created incoming :=
  match outcome with
  | NoWrite => before + incoming <=? limit
  | Selected => (removed <=? before) && (before - removed + created + incoming <=? limit)
  | NeedsRecovery => false
  end.

Theorem retirement_at_limit_needs_net_relief limit removed created incoming :
  admits_after_retirement Selected limit limit removed created incoming = true <->
  removed <= limit /\ created + incoming <= removed.
Proof. unfold admits_after_retirement. rewrite andb_true_iff, !Nat.leb_le. lia. Qed.

Theorem retirement_admission_covers_selected_successor limit before removed created incoming :
  admits_after_retirement Selected limit before removed created incoming = true ->
  before - removed + created + incoming <= limit.
Proof. unfold admits_after_retirement. rewrite andb_true_iff, !Nat.leb_le. tauto. Qed.

Theorem unselected_retirement_cannot_buy_headroom limit before removed created incoming :
  limit < before + incoming ->
  admits_after_retirement NoWrite limit before removed created incoming = false.
Proof. unfold admits_after_retirement. apply Nat.leb_gt. Qed.

Theorem uncertain_retirement_cannot_admit limit before removed created incoming :
  admits_after_retirement NeedsRecovery limit before removed created incoming = false.
Proof. reflexivity. Qed.

Example gross_retirement_does_not_buy_the_next_write :
  admits_after_retirement Selected 32 32 8 7 2 = false /\
  admits_after_retirement Selected 32 32 8 6 2 = true /\
  admits_after_retirement NoWrite 32 32 8 6 2 = false.
Proof. repeat split; reflexivity. Qed.

(* The owner applies an optional fence only to requests that would add
   debt for the exact key. Shared capacity and all normal conflicts are
   charged before this test. The fence grants no right to retire a row. *)
Definition key_admits capacity (blocked : option nat) key :=
  capacity && match blocked with None => true | Some held => negb (held =? key) end.

Theorem hot_key_alone_is_deferred capacity key : key_admits capacity (Some key) key = false.
Proof. unfold key_admits. now rewrite Nat.eqb_refl, andb_false_r. Qed.

Theorem unrelated_key_keeps_its_admission capacity blocked key :
  blocked <> key -> key_admits capacity (Some blocked) key = capacity.
Proof. unfold key_admits. intros H. apply Nat.eqb_neq in H. now rewrite H, andb_true_r. Qed.

Print Assumptions add_respects_all_limits.
Print Assumptions pool_full_refuses_even_if_dataset_fits.
Print Assumptions freeze_keeps_aggregate_charge.
Print Assumptions granting_then_selecting_does_not_double_count.
Print Assumptions foreground_leaves_progress_credit.
Print Assumptions charged_step_preserves_held_credit.
Print Assumptions one_funded_step_need_not_fund_the_next.
Print Assumptions funded_freeze_leaves_all_fold_turns.
Print Assumptions funded_prefix_keeps_suffix_credit.
Print Assumptions selected_turn_reduces_frozen_rank.
Print Assumptions installed_fold_is_a_selected_turn.
Print Assumptions enough_successful_turns_clear_the_frozen_batch.
Print Assumptions uncertain_fold_holds_replay_charge.
Print Assumptions retirement_at_limit_needs_net_relief.
Print Assumptions retirement_admission_covers_selected_successor.
Print Assumptions unselected_retirement_cannot_buy_headroom.
Print Assumptions uncertain_retirement_cannot_admit.
Print Assumptions hot_key_alone_is_deferred.
Print Assumptions unrelated_key_keeps_its_admission.
