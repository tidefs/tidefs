(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import RebakeCommitPreflight.

(* One resolved member. A command's offset and requested length are checked
   together; the surrounding ticket must bind the live member incarnation,
   owner, frontier and bytes. This model does not verify the binding. *)
Inductive sync_kind := FullSync | DataSync.
Inductive command := ReadAt (offset len : nat) | WriteAt (offset len : nat) | Sync (kind : sync_kind).

Definition command_eq (a b : command) : {a = b} + {a <> b}.
Proof. decide equality; try apply Nat.eq_dec; decide equality. Defined.

Definition cost c :=
  match c with
  | ReadAt _ n => {| read_calls := 1; read_bytes := n; write_calls := 0;
                     write_bytes := 0; barriers := 0 |}
  | WriteAt _ n => {| read_calls := 0; read_bytes := 0; write_calls := 1;
                      write_bytes := n; barriers := 0 |}
  | Sync _ => {| read_calls := 0; read_bytes := 0; write_calls := 0;
                 write_bytes := 0; barriers := 1 |}
  end.

(* A ticket fixes an ordered list of commands. Debiting and moving to
   outstanding precede provider issue, so an ambiguous submit result is not
   an excuse to reuse capacity or credit. There is no implicit I/O retry. *)
Record ticket := Ticket { plan : list command; left : work; may_have_written : bool }.
Record issued := Issued { next_ticket : ticket; pending : command }.

Definition issue (t : ticket) (request : command) : option issued :=
  match plan t with
  | nil => None
  | expected :: rest =>
      if command_eq request expected then
        if fits (cost request) (left t) then
          Some (Issued (Ticket rest (debit (left t) (cost request))
                       (may_have_written t || match request with WriteAt _ _ => true | _ => false end)) request)
        else None
      else None
  end.

Lemma issued_exact_and_charged t c x :
  issue t c = Some x ->
  plan t = c :: plan (next_ticket x) /\ pending x = c /\
  fits (cost c) (left t) = true /\ left (next_ticket x) = debit (left t) (cost c).
Proof.
  destruct t as [[|expected rest] credit dirty]; cbn [issue plan left may_have_written]; try discriminate.
  destruct (command_eq c expected) as [->|]; try discriminate.
  destruct (fits (cost expected) credit) eqn:H; try discriminate.
  intro E. inversion E. simpl. auto.
Qed.

Lemma issued_write_marks_uncertain t offset len x :
  issue t (WriteAt offset len) = Some x -> may_have_written (next_ticket x) = true.
Proof.
  destruct t as [[|expected rest] credit dirty]; cbn [issue plan left may_have_written]; try discriminate.
  destruct (command_eq (WriteAt offset len) expected) as [<-|]; try discriminate.
  destruct (fits (cost (WriteAt offset len)) credit); try discriminate.
  intro E. inversion E. simpl. destruct dirty; reflexivity.
Qed.

Lemma issue_keeps_write_marker t c x :
  may_have_written t = true -> issue t c = Some x ->
  may_have_written (next_ticket x) = true.
Proof.
  destruct t as [[|expected rest] credit dirty]; cbn [issue plan left may_have_written]; try discriminate.
  intros ->. destruct (command_eq c expected) as [->|]; try discriminate.
  destruct (fits (cost expected) credit); try discriminate.
  intro E. inversion E. reflexivity.
Qed.

Inductive state := Ready (t : ticket) | Outstanding (x : issued) | ReadOnlyFailure | RecoverSelection.

Definition submit s request : option state :=
  match s with
  | Ready t => option_map Outstanding (issue t request)
  | _ => None
  end.

(* This caller supplies terminal evidence for this exact submission. The
   command scheduler cannot accept another submission before collection. *)
Definition collect s exact :=
  match s with
  | Outstanding x =>
      if exact : bool then Ready (next_ticket x)
      else if may_have_written (next_ticket x) then RecoverSelection else ReadOnlyFailure
  | _ => s
  end.

(* Revalidation can stop a ready continuation between submissions. It does
   not retire an outstanding command, and cannot undo a prior write. *)
Definition stop s :=
  match s with
  | Ready t => if may_have_written t then RecoverSelection else ReadOnlyFailure
  | _ => s
  end.

Theorem outstanding_or_uncertain_cannot_submit x request :
  submit (Outstanding x) request = None /\ submit RecoverSelection request = None.
Proof. split; reflexivity. Qed.

Theorem stopping_needs_collection_or_recovery x t :
  may_have_written t = true ->
  stop (Outstanding x) = Outstanding x /\ stop (Ready t) = RecoverSelection.
Proof. intro H. simpl. rewrite H. split; reflexivity. Qed.

Theorem failed_write_including_dependency_tail_requires_recovery t offset len x :
  issue t (WriteAt offset len) = Some x -> collect (Outstanding x) false = RecoverSelection.
Proof. intro H. unfold collect. rewrite (issued_write_marks_uncertain _ _ _ _ H). reflexivity. Qed.

Theorem failed_command_after_write_requires_recovery t c x :
  may_have_written t = true -> issue t c = Some x -> collect (Outstanding x) false = RecoverSelection.
Proof. intros H E. unfold collect. rewrite (issue_keeps_write_marker _ _ _ H E). reflexivity. Qed.

Example no_substitution_of_equal_length_slot :
  issue (Ticket (WriteAt 240 80 :: nil) (cost (WriteAt 240 80)) false) (WriteAt 160 80) = None.
Proof. reflexivity. Qed.

Example one_short_tail_write_does_not_issue :
  issue (Ticket (WriteAt 200 96 :: nil) (cost (WriteAt 200 95)) false) (WriteAt 200 96) = None.
Proof. reflexivity. Qed.

Example a_data_sync_cannot_satisfy_a_full_sync :
  issue (Ticket (Sync FullSync :: nil) (cost (Sync FullSync)) false) (Sync DataSync) = None.
Proof. reflexivity. Qed.

Print Assumptions issued_exact_and_charged.
Print Assumptions outstanding_or_uncertain_cannot_submit.
Print Assumptions stopping_needs_collection_or_recovery.
Print Assumptions failed_write_including_dependency_tail_requires_recovery.
Print Assumptions failed_command_after_write_requires_recovery.

(* The first serial member mutation can be the terminator, before the
   canonical append. The ordinary publisher's root-only flag is distinct. *)
Inductive publication_phase := ReadOnlyPlanning | DependencyTail | RootAppend.

Definition may_have_issued_serial_write phase :=
  match phase with ReadOnlyPlanning => false | _ => true end.

Definition serial_failure phase :=
  if may_have_issued_serial_write phase then RecoverSelection else ReadOnlyFailure.

Theorem serial_failure_needs_reopen_at_or_after_tail phase :
  serial_failure phase = RecoverSelection <-> phase <> ReadOnlyPlanning.
Proof. destruct phase; simpl; intuition discriminate. Qed.

Print Assumptions serial_failure_needs_reopen_at_or_after_tail.

(* Collect a short witness or selector write as a failure, even when
   the original grant still covers later commands. *)
Corollary short_write_cannot_issue_the_remainder t offset len x request :
  issue t (WriteAt offset len) = Some x ->
  submit (collect (Outstanding x) false) request = None.
Proof.
  intro H. rewrite (failed_write_including_dependency_tail_requires_recovery _ _ _ _ H).
  reflexivity.
Qed.

Print Assumptions short_write_cannot_issue_the_remainder.

(* The staged prefix already includes its terminal header. Verification of
   the same header on either side of the barrier does not authorize a new
   tail write, and a short pre-barrier read must not issue that barrier. *)
Definition prepared_prefix start bytes tail header :=
  (WriteAt start bytes :: ReadAt tail header :: Sync DataSync ::
   ReadAt tail header :: nil)%list.

Corollary short_prepare_tail_read_cannot_sync t tail header x :
  may_have_written t = true -> issue t (ReadAt tail header) = Some x ->
  submit (collect (Outstanding x) false) (Sync DataSync) = None.
Proof.
  intros W I. rewrite (failed_command_after_write_requires_recovery _ _ _ W I).
  reflexivity.
Qed.

Print Assumptions short_prepare_tail_read_cannot_sync.
