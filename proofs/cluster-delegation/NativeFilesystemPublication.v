(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Lia List.

(* One already authenticated exclusive grant. Each step is atomic at the
   originating kernel's publication gate. Quorum authentication, recipe
   checking, VFS hook coverage, drain observations, and independent fencing
   are premises, not consequences of this model. *)
Inductive call_kind := ObservePath | ObserveAttributes | ObserveDir | ReadRange | Rename | Sync.
Definition same_kind (x y : call_kind) : bool :=
  match x, y with
  | ObservePath, ObservePath | ObserveAttributes, ObserveAttributes
  | ObserveDir, ObserveDir | ReadRange, ReadRange | Rename, Rename | Sync, Sync => true
  | _, _ => false
  end.
Lemma same_kind_eq x y : same_kind x y = true <-> x = y.
Proof. destruct x, y; cbn; intuition congruence. Qed.

Record call := Call {
  mount_id : nat;
  ticket : nat;
  kind : call_kind;
  (* Identifies the immutable authenticated edit recipe in the quorum queue;
     it is not the local ticket. Zero denotes a call with no edit. *)
  recipe : nat
}.
Definition same_call x y :=
  (mount_id x =? mount_id y) && (ticket x =? ticket y) &&
  same_kind (kind x) (kind y) && (recipe x =? recipe y).
Lemma same_call_eq x y : same_call x y = true <-> x = y.
Proof.
  destruct x, y; unfold same_call; cbn.
  rewrite !andb_true_iff, !Nat.eqb_eq, same_kind_eq. intuition congruence.
Qed.

Record gate := Gate {
  incarnation : nat;
  cursor : nat;
  closed : bool;
  inflight : option call
}.
Definition initial id := Gate id 0 false None.
Definition admit g tag op logical :=
  match closed g, inflight g with
  | false, None =>
      if (cursor g <? tag) && Bool.eqb (same_kind op Rename) (negb (logical =? 0))
      then Gate (incarnation g) tag false (Some (Call (incarnation g) tag op logical))
      else g
  | _, _ => g
  end.
Definition stop g := Gate (incarnation g) (cursor g) true (inflight g).

Inductive decision := Unverified | CurrentView | ExactCommittedEdit | FinalRefusal.
Definition may_publish k d :=
  match k, d with
  | Rename, ExactCommittedEdit => true
  | (ObservePath | ObserveAttributes | ObserveDir | ReadRange | Sync), CurrentView => true
  | _, _ => false
  end.

(* Returning false publishes neither bytes nor namespace nor success. A
   final refusal has its own terminal disposition, not a successful reply. *)
Definition publish g r d :=
  match closed g, inflight g with
  | false, Some saved =>
      if same_call saved r && may_publish (kind saved) d
      then (Gate (incarnation g) (cursor g) false None, true)
      else (g, false)
  | _, _ => (g, false)
  end.

Definition may_settle k d :=
  match k, d with
  | _, FinalRefusal | Rename, ExactCommittedEdit => true
  | _, _ => false
  end.
Definition settle_without_success g r d :=
  match inflight g with
  | Some saved =>
      if same_call saved r && may_settle (kind saved) d
      then Gate (incarnation g) (cursor g) (closed g) None else g
  | None => g
  end.

Definition may_return g references joined :=
  match inflight g with
  | Some _ => false
  | None => closed g && (references =? 0) && joined
  end.
Definition advance g fresh authenticated_return fenced :=
  if (incarnation g <? fresh) && (authenticated_return || fenced)
  then initial fresh else g.

Theorem publication_requires_exact_open_call g c d :
  snd (publish g c d) = true ->
  closed g = false /\ inflight g = Some c /\ may_publish (kind c) d = true.
Proof.
  unfold publish. destruct (closed g), (inflight g) as [s|]; try discriminate.
  destruct (same_call s c && may_publish (kind s) d) eqn:E; try discriminate.
  apply andb_true_iff in E as [I D]; apply same_call_eq in I. now subst.
Qed.
Theorem publish_rename_needs_committed_decision g c d :
  kind c = Rename -> snd (publish g c d) = true -> d = ExactCommittedEdit.
Proof.
  intros K P. apply publication_requires_exact_open_call in P as [_ [_ P]].
  rewrite K in P. destruct d; cbn in P; congruence.
Qed.
Theorem cached_observation_without_current_view_refused g c :
  snd (publish g c Unverified) = false.
Proof.
  destruct (snd (publish g c Unverified)) eqn:P; auto.
  apply publication_requires_exact_open_call in P as [_ [_ P]].
  destruct (kind c); discriminate.
Qed.
Theorem stop_blocks_admission_and_publication g tag op logical r d :
  admit (stop g) tag op logical = stop g /\
  publish (stop g) r d = (stop g, false).
Proof. repeat split. Qed.
Theorem settlement_cannot_reopen g r d :
  closed (settle_without_success (stop g) r d) = true.
Proof.
  unfold settle_without_success, stop; cbn.
  destruct (inflight g) as [s|]; auto.
  destruct (same_call s r && may_settle (kind s) d); reflexivity.
Qed.
Theorem wrong_recipe_keeps_pending g saved got d :
  inflight g = Some saved -> recipe saved <> recipe got ->
  settle_without_success g got d = g.
Proof.
  intros I N. unfold settle_without_success; rewrite I.
  destruct (same_call saved got && may_settle (kind saved) d) eqn:E; auto.
  apply andb_true_iff in E as [M _]; apply same_call_eq in M. congruence.
Qed.
Theorem pending_blocks_return g c refs joined :
  inflight g = Some c -> may_return (stop g) refs joined = false.
Proof. intro I. unfold may_return, stop; cbn. now rewrite I. Qed.
Theorem return_needs_closed_and_joined g refs joined :
  may_return g refs joined = true ->
  closed g = true /\ inflight g = None /\ refs = 0 /\ joined = true.
Proof.
  unfold may_return. destruct (inflight g); try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. intuition.
Qed.
Theorem no_fence_no_return_no_takeover g fresh :
  advance g fresh false false = g.
Proof. unfold advance. cbn. now rewrite andb_false_r. Qed.
Theorem late_reply_refused_even_when_successor_reuses_ticket old fresh tag op logical d :
  old < fresh ->
  snd (publish (admit (initial fresh) tag op logical) (Call old tag op logical) d) = false.
Proof.
  intro H. destruct (snd (publish _ _ _)) eqn:P; auto.
  apply publication_requires_exact_open_call in P as [_ [P _]].
  unfold admit, initial in P; cbn in P.
  destruct tag as [|tag]; cbn in P; try discriminate.
  destruct (Bool.eqb (same_kind op Rename) (negb (logical =? 0)));
    inversion P. lia.
Qed.

(* The syscall prepares complete records in kernel memory. Each record
   includes its successor cookie, including the last record. Preparation
   may fault but does not publish; this operation models the final nofault
   copy attempt and position choice together under the same gate.
   Layout, snapshot ordering, logical row packing, and byte-copy behavior
   are premises. A partial fault can touch a prefix only after admission. *)
Record directory_batch := DirectoryBatch {
  batch_call : call;
  first_cookie : nat;
  final_cookie : nat;
  batch_bytes : list nat
}.

Inductive directory_effect :=
  | NoDirectoryOutput
  | DirectoryFault (touched : list nat)
  | DirectorySuccess (bytes : list nat).

Definition commit_directory g authority position budget (batch : directory_batch)
    copied (fault : bool) :=
  let r := batch_call batch in
  let valid := same_kind (kind r) ObserveDir && (position =? first_cookie batch) &&
               (position <=? final_cookie batch) && (length (batch_bytes batch) <=? budget) in
  if valid && snd (publish g r authority) then
    if fault then (position, DirectoryFault (firstn copied (batch_bytes batch)))
    else (final_cookie batch, DirectorySuccess (batch_bytes batch))
  else (position, NoDirectoryOutput).

Theorem stopped_dirent_copy_leaves_bytes_and_cookie g d pos budget batch copied fault :
  commit_directory (stop g) d pos budget batch copied fault = (pos, NoDirectoryOutput).
Proof. unfold commit_directory, publish, stop; cbn. now rewrite andb_false_r. Qed.

Theorem unverified_directory_cannot_publish_even_eof g pos budget batch copied fault :
  commit_directory g Unverified pos budget batch copied fault = (pos, NoDirectoryOutput).
Proof.
  unfold commit_directory. rewrite cached_observation_without_current_view_refused.
  now rewrite andb_false_r.
Qed.

Theorem stale_directory_cookie_leaves_bytes_and_position g d pos budget batch copied fault :
  pos <> first_cookie batch ->
  commit_directory g d pos budget batch copied fault = (pos, NoDirectoryOutput).
Proof.
  intros H. apply Nat.eqb_neq in H. unfold commit_directory. rewrite H.
  now repeat rewrite andb_false_r.
Qed.

Theorem committed_directory_copy_fault_never_moves_cookie g d pos budget batch copied next bytes :
  commit_directory g d pos budget batch copied true = (next, DirectoryFault bytes) ->
  next = pos /\ bytes = firstn copied (batch_bytes batch) /\
  closed g = false /\ inflight g = Some (batch_call batch) /\ d = CurrentView.
Proof.
  unfold commit_directory.
  destruct (same_kind (kind (batch_call batch)) ObserveDir && (pos =? first_cookie batch) &&
           (pos <=? final_cookie batch) && (length (batch_bytes batch) <=? budget) &&
           snd (publish g (batch_call batch) d)) eqn:H; try discriminate.
  intros [= <- <-]. repeat rewrite andb_true_iff in H.
  destruct H as [[[[K _] _] _] P]. apply same_kind_eq in K.
  apply publication_requires_exact_open_call in P as [C [I P]].
  rewrite K in P. destruct d; cbn in P; try discriminate. auto.
Qed.

Theorem successful_dirent_copy_binds_bytes_and_final_cookie g d pos budget batch copied fault next bytes :
  commit_directory g d pos budget batch copied fault = (next, DirectorySuccess bytes) ->
  bytes = batch_bytes batch /\ length bytes <= budget /\ next = final_cookie batch /\
  pos = first_cookie batch /\ pos <= next /\
  kind (batch_call batch) = ObserveDir /\ closed g = false /\
  inflight g = Some (batch_call batch) /\ d = CurrentView.
Proof.
  unfold commit_directory.
  destruct (same_kind (kind (batch_call batch)) ObserveDir && (pos =? first_cookie batch) &&
           (pos <=? final_cookie batch) && (length (batch_bytes batch) <=? budget) &&
           snd (publish g (batch_call batch) d)) eqn:H; try discriminate.
  destruct fault; try discriminate. intros [= <- <-]. repeat rewrite andb_true_iff in H.
  destruct H as [[[[K F] N] L] P]. apply same_kind_eq in K.
  apply Nat.eqb_eq in F; apply Nat.leb_le in N, L.
  apply publication_requires_exact_open_call in P as [C [I P]].
  rewrite K in P. destruct d; cbn in P; try discriminate. auto 12.
Qed.

Print Assumptions publication_requires_exact_open_call.
Print Assumptions publish_rename_needs_committed_decision.
Print Assumptions cached_observation_without_current_view_refused.
Print Assumptions stop_blocks_admission_and_publication.
Print Assumptions settlement_cannot_reopen.
Print Assumptions wrong_recipe_keeps_pending.
Print Assumptions pending_blocks_return.
Print Assumptions return_needs_closed_and_joined.
Print Assumptions no_fence_no_return_no_takeover.
Print Assumptions late_reply_refused_even_when_successor_reuses_ticket.
Print Assumptions stopped_dirent_copy_leaves_bytes_and_cookie.
Print Assumptions unverified_directory_cannot_publish_even_eof.
Print Assumptions stale_directory_cookie_leaves_bytes_and_position.
Print Assumptions committed_directory_copy_fault_never_moves_cookie.
Print Assumptions successful_dirent_copy_binds_bytes_and_final_cookie.
