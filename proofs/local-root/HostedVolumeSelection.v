(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.

(* A birth stands for a member, topology, payload location and receipt
   location. The export borrow fixes the dirty overlay. A successful host
   read supplies a row only after both frames and the parent digest verify. *)
Record view := View {
  owner : nat;
  root : nat;
  map_births : list nat;
  data_births : list nat
}.

Definition current (v w : view) : bool :=
  (owner v =? owner w) && (root v =? root w) &&
  (if list_eq_dec Nat.eq_dec (map_births v) (map_births w) then true else false) &&
  (if list_eq_dec Nat.eq_dec (data_births v) (data_births w) then true else false).

Lemma exact_view v w : current v w = true -> v = w.
Proof.
  unfold current. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[A B] M] D].
  destruct (list_eq_dec Nat.eq_dec (map_births v) (map_births w)) as [E|]; [|discriminate].
  destruct (list_eq_dec Nat.eq_dec (data_births v) (data_births w)) as [F|]; [|discriminate].
  destruct v, w. cbn in A, B, E, F. now subst.
Qed.

Inductive transfer :=
  | RefusedBeforePost
  | Posted
  | Lost
  | TerminalError
  | Verified.

(* Unknown custody leaves the generation charged and fences this import.
   A terminal error can release a pin but cannot authorize a reply. *)
Definition release_pin t :=
  match t with Posted | Lost => false | _ => true end.

Definition accepted t :=
  match t with Verified => true | _ => false end.

Definition finish (selected live : view) (registration_live : bool)
    (map : transfer) (rows : list transfer) :=
  registration_live && current selected live && accepted map && forallb accepted rows.

Theorem no_release_on_unknown_custody :
  release_pin Posted = false /\ release_pin Lost = false.
Proof. split; reflexivity. Qed.

Theorem reply_requires_exact_rejoin selected live registered map rows :
  finish selected live registered map rows = true ->
  selected = live /\ registered = true /\ map = Verified /\
  (forall row, In row rows -> row = Verified).
Proof.
  unfold finish. rewrite !andb_true_iff. intros [[[R V] M] P].
  apply exact_view in V. split; [exact V|]. split; [exact R|].
  split; [now destruct map|]. rewrite forallb_forall in P.
  intros row H. specialize (P row H). now destruct row.
Qed.

Theorem no_partial_reply selected live registered map rows bad :
  In bad rows -> bad <> Verified -> finish selected live registered map rows = false.
Proof.
  intros InRows Bad. destruct (finish selected live registered map rows) eqn:E;
    [|reflexivity]. apply reply_requires_exact_rejoin in E as [_ [_ [_ Rows]]].
  exfalso. now apply Bad, Rows.
Qed.

(* No payload read is required for a hole. Verified absence and the same
   live map are still required. A prepared write has no publication right. *)
Theorem hole_still_needs_exact_map selected live registered map :
  finish selected live registered map [] = true -> selected = live /\ map = Verified.
Proof.
  intro H. apply reply_requires_exact_rejoin in H as [V [_ [M _]]]. auto.
Qed.

Definition publish (prepared admitted barrier selected : bool) :=
  prepared && admitted && barrier && selected.

Theorem preparation_is_not_publication admitted barrier selected :
  publish true admitted barrier selected = true ->
  admitted = true /\ barrier = true /\ selected = true.
Proof. unfold publish. cbn. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions no_release_on_unknown_custody.
Print Assumptions reply_requires_exact_rejoin.
Print Assumptions no_partial_reply.
Print Assumptions hole_still_needs_exact_map.
Print Assumptions preparation_is_not_publication.

(* A mirror row describes both original members, not two attempts at an
   interchangeable replica. The prior barrier may hide evidence; it does
   not confer a lease or authorize a reply. Leases leave the map stage
   before the second capture; rejoin observes both births again. *)
Definition mirror_pair left right wire_equal payload_equal :=
  accepted left && accepted right && wire_equal && payload_equal.

Definition mirror_reply selected live registered prior_visible map data :=
  prior_visible && finish selected live registered map data.

Theorem mirror_pair_needs_both_verified left right wire bytes :
  mirror_pair left right wire bytes = true ->
  left = Verified /\ right = Verified /\ wire = true /\ bytes = true.
Proof.
  unfold mirror_pair. rewrite !andb_true_iff.
  intros [[[L R] W] B]. destruct left, right; simpl in *; try discriminate; auto.
Qed.

Theorem prior_barrier_hiding_evidence_cannot_authorize_reply selected live registered map data :
  mirror_reply selected live registered false map data = false.
Proof. reflexivity. Qed.

Theorem mirror_lease_release_does_not_authorize_reply selected live registered map data :
  selected <> live -> mirror_reply selected live registered true map data = false.
Proof.
  intro Changed. destruct (mirror_reply selected live registered true map data) eqn:E; [|reflexivity].
  unfold mirror_reply in E. simpl in E.
  apply reply_requires_exact_rejoin in E as [Same _]. contradiction.
Qed.

(* The registration belongs to the standalone Pool, not a particular
   export. Both read stages return their admission wake before trying to
   reenter the owner. A wake is not a new pin or permission to serve. *)
Module Standalone.
Definition next_stage (released open_turn live same : bool) :=
  released && open_turn && live && same.
Theorem no_new_pin_behind_the_closed_turn released live same :
  next_stage released false live same = false.
Proof. now destruct released. Qed.

Theorem awake_is_not_current open_turn live :
  next_stage true open_turn live false = false.
Proof. unfold next_stage. now rewrite andb_false_r. Qed.

(* A pre-post shape refusal alone can enter the guarded reader. A
   transfer error, including an unknown terminal, is not a shape change. *)
Definition use_guarded (supported : bool) (t : transfer) :=
  match t with RefusedBeforePost => negb supported | _ => false end.
Theorem no_retry_after_issue supported t :
  t <> RefusedBeforePost -> use_guarded supported t = false.
Proof. destruct t; simpl; intuition. Qed.

(* A prepared input still has to enter normal edit admission. Failure
   of any window prevents admission of the entire request. *)
Definition admit_input (windows : list bool) (live current : bool) :=
  forallb (fun x => x) windows && live && current.
Theorem no_partial_edit before after live current :
  admit_input (before ++ false :: after) live current = false.
Proof. unfold admit_input. rewrite forallb_app. simpl. now rewrite andb_false_r. Qed.

Definition export_allowed (carrier siblings registered drained : bool) :=
  carrier && siblings && registered && drained.
Theorem export_needs_host_retirement carrier siblings registered drained :
  export_allowed carrier siblings registered drained = true ->
  carrier = true /\ siblings = true /\ registered = true /\ drained = true.
Proof. unfold export_allowed. now rewrite !andb_true_iff, !and_assoc. Qed.
Theorem lost_import_cannot_export carrier siblings drained :
  export_allowed carrier siblings false drained = false.
Proof. unfold export_allowed. now rewrite andb_false_r. Qed.
End Standalone.
Print Assumptions Standalone.no_new_pin_behind_the_closed_turn.
Print Assumptions Standalone.awake_is_not_current.
Print Assumptions Standalone.no_retry_after_issue.
Print Assumptions Standalone.no_partial_edit.
Print Assumptions Standalone.export_needs_host_retirement.
Print Assumptions Standalone.lost_import_cannot_export.

(* An exclusive export borrow fixes the request and its dirty overlay.
   A pause gives back only the owner mutex, never the request. This is
   admission, not a second invocation of a WRITE or its FUA barrier. *)
Module VolumeAdmission.
Inductive gate := Open | Contended | Failed.
Inductive action := Admit | Rejoin | Again | Stop.
Definition decide (g : gate) (time_left : bool) :=
  match g with
  | Open => Admit
  | Contended => if time_left then Rejoin else Again
  | Failed => Stop
  end.

Theorem only_contention_can_pause g t :
  decide g t = Rejoin \/ decide g t = Again -> g = Contended.
Proof. destruct g, t; simpl; intuition discriminate. Qed.

Definition stage (request live : view) g t :=
  match decide g t with
  | Admit => current request live
  | _ => false
  end.
Theorem wake_needs_the_original_export request live g t :
  stage request live g t = true -> request = live /\ g = Open.
Proof.
  destruct g, t; unfold stage; simpl; try discriminate;
    intro H; split; auto using exact_view.
Qed.

(* A pre-custody decline can only move to an independently funded
   publisher on an exclusive turn. In particular the bounded publisher's
   shape refusal says nothing about space on that other path. *)
Inductive custody := Declined | Transferred | Uncertain.
Definition guarded (c : custody) (exclusive verified funded : bool) :=
  match c with Declined => exclusive && verified && funded | _ => false end.
Theorem no_second_publisher c exclusive verified funded :
  guarded c exclusive verified funded = true ->
  c = Declined /\ exclusive = true /\ verified = true /\ funded = true.
Proof. destruct c, exclusive, verified, funded; simpl; intuition discriminate. Qed.

Theorem paid_suffix_keeps_peers (paid suffix own protected free : nat) :
  paid + suffix <= own -> own - paid + protected <= free ->
  suffix + protected <= free.
Proof. lia. Qed.
End VolumeAdmission.
Print Assumptions VolumeAdmission.only_contention_can_pause.
Print Assumptions VolumeAdmission.wake_needs_the_original_export.
Print Assumptions VolumeAdmission.no_second_publisher.
Print Assumptions VolumeAdmission.paid_suffix_keeps_peers.

(* An offered peer stays in its original slot until the single serial
   owner either declines it without writing or returns one joint result.
   Once the decision is made, the unique export borrow stays with that
   request through guard or provider collection, never with both. *)
Module StandalonePublication.
Inductive joint := Unpaired | CleanDecline | BothSelected | PairError.
Inductive transfer := NoOffer | BeforeIssue | InProvider | FailedPost.
Inductive disposition := Guard | Join | Both | Fail.
Definition choose (pair : joint) (local registered : bool) (t : transfer) :=
  match pair with
  | BothSelected => Both
  | PairError => Fail
  | _ => match t with
         | NoOffer | BeforeIssue => Guard
         | InProvider => if local && registered then Join else Fail
         | FailedPost => Fail
         end
  end.
Theorem joint_is_terminal local registered t :
  choose BothSelected local registered t = Both /\
  choose PairError local registered t = Fail.
Proof. split; reflexivity. Qed.
Theorem standalone_needs_local_registration pair local registered t :
  choose pair local registered t = Join ->
  local = true /\ registered = true /\ t = InProvider.
Proof. destruct pair, local, registered, t; simpl; intuition discriminate. Qed.
Theorem custody_excludes_guard pair local registered :
  choose pair local registered InProvider <> Guard /\
  choose pair local registered FailedPost <> Guard.
Proof. destruct pair, local, registered; split; discriminate. Qed.
Definition acknowledges (d : disposition) (request live : view) (canonical : bool) :=
  match d with
  | Join => current request live && canonical
  | _ => false
  end.
Theorem body_join_does_not_finish_fua request live :
  acknowledges Join request live false = false.
Proof. unfold acknowledges. now rewrite andb_false_r. Qed.
Theorem one_export_until_selection request live selected :
  acknowledges Join request live selected = true -> request = live /\ selected = true.
Proof.
  unfold acknowledges. rewrite andb_true_iff. intros [H S].
  split; [now apply exact_view | exact S].
Qed.
End StandalonePublication.
Print Assumptions StandalonePublication.joint_is_terminal.
Print Assumptions StandalonePublication.standalone_needs_local_registration.
Print Assumptions StandalonePublication.custody_excludes_guard.
Print Assumptions StandalonePublication.body_join_does_not_finish_fua.
Print Assumptions StandalonePublication.one_export_until_selection.
