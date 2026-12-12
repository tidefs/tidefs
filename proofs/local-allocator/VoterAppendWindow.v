(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* One unit is an aligned frame. A seal binds the member's geometry and its
   verified enrollment. [None] denotes torn or unreadable; a contradictory
   well-formed record is rejected by the wire layer, not fed into this model.
   A cut can affect the record being written, not the untouched copy. *)
Definition seal := option nat.
Definition copies := (seal * seal)%type.
Definition highest (c : copies) : option nat :=
  match c with
  | (Some a, Some b) => Some (Nat.max a b)
  | (Some a, None) | (None, Some a) => Some a
  | _ => None
  end.
Definition keep_first (c : copies) :=
  match c with
  | (Some a, Some b) => b <=? a
  | (Some _, None) => true
  | _ => false
  end.
Definition update_weak (c : copies) (w : seal) : copies :=
  if keep_first c then (fst c, w) else (w, snd c).
Definition update_other (c : copies) (w : seal) (confirmed : nat) : copies :=
  if keep_first c then (w, Some confirmed) else (Some confirmed, w).

Lemma weak_keeps_known_limit c top w :
  highest c = Some top ->
  exists n, highest (update_weak c w) = Some n /\ top <= n.
Proof.
  destruct c as [[a|] [b|]], w as [w|]; simpl; intros E; try discriminate;
    injection E as <-; unfold update_weak, keep_first; simpl; try (eexists; split; [reflexivity|lia]).
  all: destruct (b <=? a) eqn:B; simpl;
       try apply Nat.leb_le in B; try apply Nat.leb_gt in B;
       eexists; split; try reflexivity; lia.
Qed.

Lemma second_write_keeps_confirmed_limit c top w :
  exists n, highest (update_other c w top) = Some n /\ top <= n.
Proof.
  unfold update_other. destruct (keep_first c), w; simpl;
    eexists; split; try reflexivity; lia.
Qed.


(* Recovery with an unfinished edit discards unused credit. It never writes at an address for which a
   prior incarnation could have submitted I/O, even after another failed seal
   update. The two comparisons also cover cuts during takeover publication. *)
Inductive event : copies -> nat -> copies -> nat -> Prop :=
| cut_first c high before future w :
    highest c = Some before -> high <= before -> before <= future ->
    (w = None \/ exists n, w = Some n /\ n <= future) ->
    event c high (update_weak c w) high
| cut_second c high before future w :
    highest c = Some before -> high <= before -> before <= future ->
    (w = None \/ exists n, w = Some n /\ n <= future) ->
    event c high (update_other c w future) high
| admitted_write c high future offset :
    highest c = Some future -> c = (Some future, Some future) ->
    high <= offset -> offset < future ->
    event c high c (S offset).

Definition covers c high := exists top, highest c = Some top /\ high <= top.
Theorem each_cut_or_write_preserves_spent_boundary c high c' high' :
  event c high c' high' -> covers c' high'.
Proof.
  intros H; destruct H as [c high before future w H L M W|c high before future w H L M W|c high future offset H C L M]; unfold covers.
  - destruct (weak_keeps_known_limit c before w H) as (n&E&Top); exists n; split; [exact E|lia].
  - destruct (second_write_keeps_confirmed_limit c future w) as (n&E&Top); exists n; split; [exact E|lia].
  - exists future; split; [assumption|lia].
Qed.

Inductive history : copies -> nat -> copies -> nat -> Prop :=
| nil_history c high : history c high c high
| more_history c high middle hm last hl :
    history c high middle hm -> event middle hm last hl -> history c high last hl.

Theorem recovered_owner_never_reenters_spent_prefix c high c' high' top :
  covers c high -> history c high c' high' -> highest c' = Some top -> high' <= top.
Proof.
  intros C H E. assert (C' : covers c' high').
  { destruct H; [exact C|eapply each_cut_or_write_preserves_spent_boundary; eassumption]. }
  destruct C' as (n&S&L). congruence.
Qed.

(* Guard for all canonical frame writes. An inclusive endpoint would allow
   one write after the durable credit and invalidate recovery's bound. *)
Definition permitted (start limit offset : nat) := (start <=? offset) && (offset <? limit).
Theorem permission_is_a_half_open_interval start limit offset :
  permitted start limit offset = true <-> start <= offset < limit.
Proof. unfold permitted; now rewrite Bool.andb_true_iff, Nat.leb_le, Nat.ltb_lt. Qed.


(* The durable journal counts successful first decisions, not Raft indices.
   Every submission, including the takeover allocator, is for an edit that
   is already durable and not yet selected. Publication covers all submissions
   in its allocator and advances the edit cursor atomically. Cuts and control
   records change neither count. No rollback of a stable journal or root. *)
Inductive voter_history : nat -> nat -> nat -> nat -> Prop :=
| enrolled start : voter_history 0 0 start start
| log_success durable selected frontier high :
    voter_history durable selected frontier high ->
    voter_history (S durable) selected frontier high
| submit_frame durable selected frontier high at_frame :
    voter_history durable selected frontier high -> selected < durable ->
    high <= at_frame ->
    voter_history durable selected frontier (S at_frame)
| select_edit durable selected frontier high next :
    voter_history durable selected frontier high -> selected < durable ->
    high <= next ->
    voter_history durable (S selected) next high.

Theorem completed_cursor_covers_submissions durable selected frontier high :
  voter_history durable selected frontier high ->
  selected <= durable /\ (selected = durable -> high <= frontier).
Proof. induction 1; lia. Qed.

Definition recover_start (complete mirrored : bool) (frontier top : nat) :=
  if complete && mirrored then frontier else top.

Theorem restart_never_reenters_submitted_frames durable selected frontier high
    complete mirrored top :
  voter_history durable selected frontier high -> high <= top ->
  (complete = true -> selected = durable) ->
  high <= recover_start complete mirrored frontier top.
Proof.
  intros H bound exact_cursor. apply completed_cursor_covers_submissions in H.
  destruct complete, mirrored; simpl; try assumption. apply (proj2 H). now apply exact_cursor.
Qed.

Theorem interrupted_edit_discards_credit durable selected frontier high
    complete mirrored top :
  voter_history durable selected frontier high -> selected < durable ->
  (complete = true -> selected = durable) ->
  recover_start complete mirrored frontier top = top.
Proof. intros H gap equal. destruct complete; [specialize (equal eq_refl); lia|reflexivity]. Qed.

(* Only the first refill after abandoning credit. One allocator followed by
   the pending edit. During either seal write a cut can preserve the old
   bound or expose at most the proposed new one. After the seal neither
   takeover nor the edit needs a further refill before root selection. *)
Definition retry_limit (start frames : nat) := start + S frames.

Theorem one_refill_covers_allocator_and_edit start frames offset :
  permitted start (retry_limit start frames) offset = true <->
  offset = start \/ (S start <= offset < S start + frames).
Proof. rewrite permission_is_a_half_open_interval. unfold retry_limit. lia. Qed.

Theorem retry_seal_cut_bounded c start frames written :
  highest c = Some start ->
  (written = None \/ exists n, written = Some n /\ n <= retry_limit start frames) ->
  forall interrupted,
    (interrupted = update_weak c written \/
     interrupted = update_other c written (retry_limit start frames)) ->
    exists next, highest interrupted = Some next /\
                 start <= next <= retry_limit start frames.
Proof.
  intros H W interrupted [-> | ->];
    destruct c as [[a|] [b|]], written as [w|]; simpl in H; try discriminate;
    injection H as <-; unfold update_weak, update_other, keep_first;
    simpl; try destruct (b <=? a) eqn:B;
    try apply Nat.leb_le in B; try apply Nat.leb_gt in B;
    destruct W as [E|[n [E N]]]; try discriminate; try injection E as <-;
    unfold retry_limit in *.
  all: eexists; split; [reflexivity | lia].
Qed.

Inductive retry_cuts (frames : nat) : nat -> nat -> nat -> Prop :=
| no_cut start : retry_cuts frames 0 start start
| retry_cut k start next last :
    start <= next <= retry_limit start frames -> retry_cuts frames k next last ->
    retry_cuts frames (S k) start last.

Theorem repeated_retry_funds_suffix frames k start last suffix capacity :
  retry_cuts frames k start last ->
  start + S k * S frames + suffix <= capacity ->
  retry_limit last frames + suffix <= capacity.
Proof.
  intros H. induction H; unfold retry_limit in *; simpl in *; lia.
Qed.

(* A normal refill belongs to the whole edit, not just its unsubmitted
   part. A crash before selection abandons the maximum surviving limit.
   The same seal update proof applies with [frames = width - 1]. *)
Definition edit_limit (frontier width capacity : nat) := Nat.min (frontier + width) capacity.

Theorem crossing_refill_covers_edit frontier width capacity old demand :
  frontier <= old < frontier + demand ->
  demand <= width -> frontier + demand <= capacity ->
  old < edit_limit frontier width capacity /\
  frontier + demand <= edit_limit frontier width capacity <= frontier + width.
Proof. unfold edit_limit. lia. Qed.

(* Advance spends precisely the successful edit. Interrupt includes the
   next allocator; if even that allocator is interrupted we can charge it
   conservatively both here and in the following attempt. *)
Inductive append_run (width : nat) : nat -> nat -> nat -> nat -> Prop :=
| at_stop start : append_run width start 0 0 start
| advance_edit start charge cuts last demand :
    append_run width start charge cuts last -> demand <= width ->
    append_run width start (charge + demand) cuts (last + demand)
| interrupt_edit start charge cuts last limit :
    append_run width start charge cuts last -> last <= limit <= last + width ->
    append_run width start charge (S cuts) (S limit).

Theorem interrupted_suffix_bound width start charge cuts last rest budget capacity :
  append_run width start charge cuts last ->
  cuts <= budget -> start + charge + rest + budget * S width <= capacity ->
  last + rest + (budget - cuts) * S width <= capacity.
Proof.
  intros H. assert (B : last <= start + charge + cuts * S width).
  { induction H; simpl in *; lia. }
  intros C E. rewrite Nat.mul_sub_distr_r. apply Nat.mul_le_mono_r with (p := S width) in C. lia.
Qed.

Example two_overwrites_straddle :
  edit_limit 30 32 108 = 62 /\ edit_limit 69 32 108 = 101 /\
  30 + 6 + 6 + 2 * 33 = 108.
Proof. repeat split; reflexivity. Qed.
