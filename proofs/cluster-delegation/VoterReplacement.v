(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

Inductive slot := One | Two | Three | Four.
Definition slot_eq_dec (a b : slot) : {a = b} + {a <> b}.
Proof. decide equality. Defined.
Definition old := [One; Two; Three].
Definition next := [One; Two; Four].
Definition majority (members : list slot) (answers : slot -> Prop) :=
  exists a b, a <> b /\ In a members /\ In b members /\ answers a /\ answers b.

(* The phases are the applied projection of one Raft journal. Intent binds
   the hold and exact predecessor closure; it does not change the voter set. *)
Inductive phase := Original | Prepared | Joint | Replaced.
Definition quorum (p : phase) answers :=
  match p with
  | Original | Prepared => majority old answers
  | Joint => majority old answers /\ majority next answers
  | Replaced => majority next answers
  end.

(* The filesystem journal starts at Original. Its only membership entry
   is the original roster at index zero. Neither data nor blank entries
   change the voting phase. Block replacement has a separate domain. *)
Inductive filesystem_entry := SeedSeats | FileCommand | ElectionBlank.
Definition apply_seats (p : phase) (e : filesystem_entry) :=
  match e with SeedSeats => Original | _ => p end.
Definition not_retired p sender : Prop :=
  match p with Replaced => In sender next | _ => True end.

(* This gate only dispatches the authenticated request to Raft. It
   supplies neither a grant nor a vote. In particular slot four is not
   authenticated as a filesystem voter, even at an empty prefix. *)
Theorem filesystem_probe_needs_no_apply_lock prefix sender answers :
  let p := fold_left apply_seats prefix Original in
  (In sender old /\ not_retired p sender <-> In sender old) /\
  (quorum p answers <-> majority old answers).
Proof.
  assert (F : fold_left apply_seats prefix Original = Original).
  { induction prefix as [|e tail IH]; [reflexivity|]. destruct e; exact IH. }
  rewrite F. unfold not_retired, quorum. tauto.
Qed.

Theorem joint_refuses_old_or_new_minority answers :
  (~ majority old answers \/ ~ majority next answers) -> ~ quorum Joint answers.
Proof. intros [N|N] [A B]; contradiction. Qed.

(* Replication progress counts only voters that actually matched the index.
   Reordering the progress table does not supply another matching voter. *)
Definition matched_quorum p (matched : slot -> nat) index :=
  quorum p (fun voter => index <= matched voter).

Theorem joint_commit_requires_matching_majorities matched index :
  (~ majority old (fun voter => index <= matched voter) \/
   ~ majority next (fun voter => index <= matched voter)) ->
  ~ matched_quorum Joint matched index.
Proof. apply joint_refuses_old_or_new_minority. Qed.

(* This is election admission, not authority to commit or serve a read.
   A reply is counted at most once, by its authenticated voter slot. *)
Record pre_vote_reply := PreVoteReply {
  pre_vote_round : nat;
  pre_vote_candidate : slot;
  pre_vote_term : nat;
  pre_vote_granted : bool
}.

Definition willing round candidate term (reply : option pre_vote_reply) : Prop :=
  reply = Some (PreVoteReply round candidate term true).

Definition permitted_campaign p round candidate term replies :=
  quorum p (fun voter => voter = candidate \/ willing round candidate term (replies voter)).

Theorem isolated_cannot_campaign p round candidate term replies :
  (forall voter, voter <> candidate -> replies voter = None) ->
  ~ permitted_campaign p round candidate term replies.
Proof.
  intros H.
  assert (only_self : forall voter,
    voter = candidate \/ willing round candidate term (replies voter) -> voter = candidate).
  { intros voter [E|E]; [exact E|].
    destruct (slot_eq_dec voter candidate) as [Y|N]; [exact Y|].
    unfold willing in E. rewrite (H voter N) in E. discriminate. }
  assert (not_majority : forall members,
    ~ majority members (fun voter => voter = candidate \/ willing round candidate term (replies voter))).
  { intros members (a & b & NE & _ & _ & A & B).
    apply NE. now rewrite (only_self a A), (only_self b B). }
  destruct p; simpl; try apply not_majority.
  intros [Q _]. now apply (not_majority old).
Qed.

Theorem stale_pre_vote_is_not_counted old_round round candidate term :
  old_round <> round -> ~ willing round candidate term
    (Some (PreVoteReply old_round candidate term true)).
Proof. unfold willing. intros NE E. inversion E. contradiction. Qed.

Theorem old_quorum_can_be_disjoint_from_new_quorum :
  exists a b : slot -> Prop, majority old a /\ majority next b /\
    (forall s, a s -> ~ b s).
Proof.
  exists (fun s => s = One \/ s = Three), (fun s => s = Two \/ s = Four).
  split.
  - exists One, Three. simpl. intuition discriminate.
  - split.
    + exists Two, Four. simpl. intuition discriminate.
    + intros s [A|A] [B|B]; subst; discriminate.
Qed.

Record closure := Closure {
  admission_index : nat;
  hold_index : nat;
  frontier_term : nat;
  frontier_index : nat;
  frontier_root : nat
}.
Definition same_closure a b :=
  (admission_index a =? admission_index b) && (hold_index a =? hold_index b) &&
  (frontier_term a =? frontier_term b) && (frontier_index a =? frontier_index b) &&
  (frontier_root a =? frontier_root b).
Lemma closure_exact a b : same_closure a b = true -> a = b.
Proof.
  destruct a, b. unfold same_closure; simpl. repeat rewrite andb_true_iff.
  intros [[[[A H] T] I] R]. apply Nat.eqb_eq in A, H, T, I, R. now subst.
Qed.

(* TLS authentication of the separate service endpoint is evidence from
   an incumbent's probe; it grants no voting or holder rights by itself. *)
Definition readiness applied consensus service key_confirmed :=
  key_confirmed && same_closure applied consensus && same_closure consensus service.

Theorem candidate_requires_service_key_and_exact_closure applied consensus service key_confirmed :
  readiness applied consensus service key_confirmed = true ->
  key_confirmed = true /\ consensus = applied /\ service = applied.
Proof.
  unfold readiness. do 2 rewrite andb_true_iff. intros [[K C] S].
  apply closure_exact in C, S. subst. auto.
Qed.

Record selection := Selection { replacement_phase : phase; hold : option nat }.
Definition intend s wanted applied reported operator : selection :=
  match replacement_phase s, hold s with
  | Original, Some active =>
      if operator && (wanted =? active) && same_closure applied reported
      then Selection Prepared (hold s) else s
  | _, _ => s
  end.
Definition resume s wanted :=
  match replacement_phase s, hold s with
  | Original, Some active | Replaced, Some active =>
      if wanted =? active then Selection (replacement_phase s) None else s
  | _, _ => s
  end.
Definition enter_joint s :=
  match replacement_phase s, hold s with
  | Prepared, Some _ => Selection Joint (hold s)
  | _, _ => s
  end.
Definition leave_joint s :=
  match replacement_phase s, hold s with
  | Joint, Some _ => Selection Replaced (hold s)
  | _, _ => s
  end.

Theorem intent_requires_current_hold_and_exact_frontier s wanted applied reported operator :
  replacement_phase s = Original ->
  replacement_phase (intend s wanted applied reported operator) = Prepared ->
  hold s = Some wanted /\ applied = reported /\ operator = true.
Proof.
  destruct s as [p h]; simpl. intros ->. destruct h as [active|]; unfold intend; simpl; try discriminate.
  destruct (operator && (wanted =? active) && same_closure applied reported) eqn:E; try discriminate.
  intros _. do 2 rewrite andb_true_iff in E. destruct E as [[O H] C].
  apply Nat.eqb_eq in H. subst. repeat split; auto using closure_exact.
Qed.

Theorem resume_before_intent_prevents_replacement active applied reported operator :
  intend (resume (Selection Original (Some active)) active) active applied reported operator =
  Selection Original None.
Proof. unfold resume. simpl. now rewrite Nat.eqb_refl. Qed.

Theorem resumed_cannot_cross_prepared_or_joint s wanted :
  replacement_phase s = Prepared \/ replacement_phase s = Joint -> resume s wanted = s.
Proof. destruct s as [p h]. simpl. intros [H|H]; subst; reflexivity. Qed.

Theorem joint_cut_preserves_hold active wanted :
  resume (enter_joint (Selection Prepared (Some active))) wanted = Selection Joint (Some active).
Proof. reflexivity. Qed.

Theorem exact_resume_after_finalization active :
  resume (leave_joint (Selection Joint (Some active))) active = Selection Replaced None.
Proof. unfold resume, leave_joint; simpl. now rewrite Nat.eqb_refl. Qed.

(* The CLI publishes a receipt for the outcome already applied by quorum.
   Failure to write the receipt does not change the selected set or resume. *)
Definition replacement_output (delivered : bool) (s : selection) (intent : nat) :=
  (s, (if delivered then 0 else 1, intent, hold s)).

Theorem failed_replacement_output_preserves_final_selection active intent :
  let after := leave_joint (Selection Joint (Some active)) in
  replacement_output false after intent = (Selection Replaced (Some active), (1, intent, Some active)).
Proof. reflexivity. Qed.

Print Assumptions failed_replacement_output_preserves_final_selection.

(* A transport success or a pinned genesis identity is not current service
   authority. During the joint interval both voting sets have to reply. *)
Definition can_serve s answering_slot answers :=
  quorum (replacement_phase s) answers /\
  match replacement_phase s with
  | Original | Prepared => In answering_slot old
  | Joint => In answering_slot old /\ In answering_slot next
  | Replaced => In answering_slot next
  end.

Theorem retired_voter_cannot_serve active answers :
  ~ can_serve (Selection Replaced active) Three answers.
Proof. unfold can_serve; simpl. intros (_ & [H|[H|[H|H]]]); discriminate || contradiction. Qed.

(* The replacement helps form a joint quorum as a witness but does not
   nominate itself until it has applied the successor configuration. *)
Definition candidate_can_nominate p := match p with Replaced => true | _ => false end.
Theorem candidate_cannot_nominate_in_joint : candidate_can_nominate Joint = false.
Proof. reflexivity. Qed.

(* Startup and live promotion use the same local check. The installed
   listener identifies its validated address, name and certificate pin. *)
Definition local_service_checked (intent local : option nat) :=
  match intent, local with
  | None, _ => true
  | Some expected, Some configured => expected =? configured
  | Some _, None => false
  end.

Definition local_candidate_can_nominate p intent local :=
  local_service_checked intent local && candidate_can_nominate p.

Theorem saved_intent_needs_exact_local_service p expected local :
  local_candidate_can_nominate p (Some expected) local = true ->
  p = Replaced /\ local = Some expected.
Proof.
  unfold local_candidate_can_nominate.
  rewrite andb_true_iff. intros [S P].
  destruct p; try discriminate P.
  destruct local as [configured|]; simpl in S; try discriminate.
  apply Nat.eqb_eq in S. subst. auto.
Qed.

Theorem pure_learner_without_service_cannot_nominate :
  local_service_checked None None = true /\
  local_candidate_can_nominate Original None None = false.
Proof. split; reflexivity. Qed.

(* Raft can use an effective joint or successor entry before this
   replica applies it. Admit a request from an eligible peer on that
   basis only for the candidate named by the applied intent and by the
   exact local service. Raft still decides whether to grant the vote. *)
Definition can_receive_candidate_vote effective intent local identity sender : bool :=
  match effective, intent with
  | (Joint | Replaced), Some expected =>
      local_service_checked (Some expected) local && identity && sender
  | _, _ => false
  end.

Theorem candidate_vote_requires_roster_intent_and_service effective intent local identity sender :
  can_receive_candidate_vote effective intent local identity sender = true ->
  (effective = Joint \/ effective = Replaced) /\ identity = true /\ sender = true /\
  exists expected, intent = Some expected /\ local = Some expected.
Proof.
  destruct effective, intent as [expected|], local as [configured|], identity, sender;
    simpl; intros H; repeat rewrite andb_false_r in H; try discriminate;
    repeat rewrite andb_true_r in H; apply Nat.eqb_eq in H; subst;
    repeat split; try reflexivity; try (left; reflexivity); try (right; reflexivity);
    exists configured; auto.
Qed.

Theorem pending_joint_allows_receiving_a_vote_request_not_campaign_or_service expected active answers :
  can_receive_candidate_vote Joint (Some expected) (Some expected) true true = true /\
  local_candidate_can_nominate Prepared (Some expected) (Some expected) = false /\
  ~ can_serve (Selection Prepared active) Four answers.
Proof.
  unfold can_receive_candidate_vote, local_candidate_can_nominate, local_service_checked,
    candidate_can_nominate, can_serve, old.
  rewrite Nat.eqb_refl. simpl. intuition discriminate.
Qed.

Print Assumptions candidate_vote_requires_roster_intent_and_service.
Print Assumptions pending_joint_allows_receiving_a_vote_request_not_campaign_or_service.

(* An original can hear the exact promoted candidate while the original's
   effective roster is still joint. The candidate must report a log beyond
   that joint entry. The candidate's own final-apply gate is unchanged. *)
Definition accepts_promoted_request effective receiver identity joint_index candidate_tail : Prop :=
  In receiver old /\ In receiver next /\ identity = true /\
  match effective with
  | Joint => joint_index < candidate_tail
  | Replaced => True
  | _ => False
  end.

Theorem lagging_original_can_hear_promoted joint_index candidate_tail :
  joint_index < candidate_tail ->
  accepts_promoted_request Joint One true joint_index candidate_tail.
Proof.
  intros H. repeat split; simpl; auto.
Qed.

Theorem promoted_request_needs_binding_and_successor_peer effective receiver identity joint_index candidate_tail :
  accepts_promoted_request effective receiver identity joint_index candidate_tail ->
  identity = true /\ receiver <> Three /\
  (effective = Replaced \/ (effective = Joint /\ joint_index < candidate_tail)).
Proof.
  intros (_ & N & I & P). split; [exact I|].
  split.
  - intros ->. simpl in N. intuition discriminate.
  - destruct effective; simpl in P; tauto.
Qed.

Print Assumptions lagging_original_can_hear_promoted.
Print Assumptions promoted_request_needs_binding_and_successor_peer.

(* The journal binding checks the leaf; reopening slot 4 also checks the
   address and name in its applied admission before starting Raft. *)
Record consensus_identity := ConsensusIdentity { address : nat; name : nat; pin : nat }.
Definition learner_start admission local :=
  match admission, local with
  | None, _ => true
  | Some expected, Some configured =>
      (address expected =? address configured) && (name expected =? name configured)
      && (pin expected =? pin configured)
  | Some _, None => false
  end.

Theorem learner_reopen_requires_exact_admitted_consensus expected local :
  learner_start (Some expected) local = true -> local = Some expected.
Proof.
  destruct expected as [ea en ep], local as [[la ln lp]|]; simpl; try discriminate.
  repeat rewrite andb_true_iff. intros [[A N] P].
  apply Nat.eqb_eq in A, N, P. now subst.
Qed.

(* The applied slot binds the exact consensus identity to its first index.
   Admission output and readiness observations do not change this binding. *)
Definition learner_receipt (admitted : consensus_identity * nat) (candidate : consensus_identity) :=
  if learner_start (Some (fst admitted)) (Some candidate) then Some (snd admitted) else None.

Definition learner_output {A : Type} (delivered : bool) (s : selection) (response : A) :=
  (s, (if delivered then 0 else 1, response)).

Theorem failed_learner_output_preserves_exact_admission identity index active candidate :
  let s := Selection Original (Some active) in
  learner_output false s index = (s, (1, index)) /\
  learner_receipt (identity, index) identity = Some index /\
  (learner_receipt (identity, index) candidate = Some index -> candidate = identity).
Proof.
  simpl. split; [reflexivity|]. split.
  - unfold learner_receipt, learner_start. simpl. now rewrite !Nat.eqb_refl.
  - unfold learner_receipt. simpl fst. destruct (learner_start _ _) eqn:E; [|discriminate].
    intros _. now apply learner_reopen_requires_exact_admitted_consensus in E; inversion E.
Qed.

Theorem failed_learner_readiness_reports_exact_frontier frontier :
  learner_output false (Selection Original (Some (hold_index frontier))) frontier =
  (Selection Original (Some (hold_index frontier)), (1, frontier)).
Proof. reflexivity. Qed.

Print Assumptions failed_learner_output_preserves_exact_admission.
Print Assumptions failed_learner_readiness_reports_exact_frontier.

Theorem old_two_including_retired_cannot_confirm active :
  ~ can_serve (Selection Replaced active) One (fun s => s = One \/ s = Three).
Proof.
  intros [[a [b [D [A [B [X Y]]]]]] _].
  destruct X, Y; subst; simpl in *; intuition discriminate.
Qed.

(* Exact replacement operands include both pins, the retiring slot and
   readiness frontier.  An authenticated request may recover a historical
   receipt, not a new grant.  Finishing a saved but incomplete intent still
   runs through membership quorum. *)
Inductive retry_step := Refuse | Probe | Finish | Receipt.

Definition retry (old exact finalized authenticated : bool) :=
  if authenticated then
    if old then if exact then if finalized then Receipt else Finish else Refuse
    else Probe
  else Refuse.

Theorem replacement_receipt_requires_saved_exact_intent old exact finalized authenticated :
  retry old exact finalized authenticated = Receipt ->
  old = true /\ exact = true /\ finalized = true /\ authenticated = true.
Proof. destruct old, exact, finalized, authenticated; simpl; intuition discriminate. Qed.

Theorem replacement_without_intent_requires_probe exact finalized :
  retry false exact finalized true = Probe.
Proof. reflexivity. Qed.

(* Local custody provides the saved pin, not a vote. The promoted service
   authenticates that pin and publishes only its exactly applied final intent.
   Maintenance/grant decisions still run through the live successor quorum. *)
Definition saved_route_usable (p : phase) (trusted sealed tls exact : bool) :=
  match p with
  | Replaced => trusted && sealed && tls && exact
  | _ => false
  end.

Theorem saved_route_requires_exact_final_identity p trusted sealed tls exact :
  saved_route_usable p trusted sealed tls exact = true ->
  p = Replaced /\ trusted = true /\ sealed = true /\ tls = true /\ exact = true.
Proof. destruct p, trusted, sealed, tls, exact; simpl; intuition discriminate. Qed.

Theorem saved_route_does_not_authorize_a_minority s answers trusted sealed tls exact :
  saved_route_usable (replacement_phase s) trusted sealed tls exact = true ->
  ~ majority next answers -> ~ can_serve s Four answers.
Proof.
  intros Route Minority [Live _].
  apply saved_route_requires_exact_final_identity in Route as [Final _].
  rewrite Final in Live. contradiction.
Qed.

(* Saving a hint requires a newly fetched, authenticated final route. An
   existing trusted file is compared without replacing its name or bytes. *)
Definition confirm_saved_route (fetched existing : option nat)
    (trusted file_synced dir_synced : bool) : bool :=
  match fetched, existing with
  | Some expected, Some actual =>
      trusted && Nat.eqb expected actual && file_synced && dir_synced
  | _, _ => false
  end.

Theorem saved_route_retry_requires_exact_durable_file fetched existing trusted fs ds :
  confirm_saved_route fetched existing trusted fs ds = true <->
  exists exact, fetched = Some exact /\ existing = Some exact /\
                trusted = true /\ fs = true /\ ds = true.
Proof.
  destruct fetched as [expected|], existing as [actual|]; simpl;
    try (split; [discriminate|intros (? & ? & ? & ? & ? & ?); discriminate]).
  rewrite !andb_true_iff, Nat.eqb_eq.
  split; [intros [[[-> ->] ->] ->]; now exists actual|].
  intros (? & [= ->] & [= ->] & -> & -> & ->). intuition.
Qed.

(* The receipt is printed only after the verified file has been synced.
   Failing to deliver it neither erases the hint nor supplies a vote. *)
Definition saved_route_output (delivered : bool) (existing : option nat) :=
  (existing, if delivered then 0 else 1).

Theorem failed_saved_route_output_preserves_exact_retry fetched existing trusted fs ds :
  confirm_saved_route fetched existing trusted fs ds = true ->
  let (file, status) := saved_route_output false existing in
  status = 1 /\ confirm_saved_route fetched file trusted fs ds = true.
Proof. simpl; auto. Qed.

Print Assumptions failed_saved_route_output_preserves_exact_retry.

Module SiteLoss.
(* Rename the retiring slot to Three. Each slot belongs to one site.
   For a fixed candidate and round, ready is an upper bound on usable
   replies before applying the cut, not evidence that anyone has voted. *)
Definition remaining (site : slot -> nat) (ready : slot -> Prop) down s :=
  ready s /\ site s <> down.

Lemma pair a b c (answers : slot -> Prop) :
  a <> b -> a <> c -> b <> c ->
  majority [a; b; c] answers <->
  (answers a /\ answers b) \/ (answers a /\ answers c) \/ (answers b /\ answers c).
Proof.
  intros AB AC BC. split.
  - intros (x & y & D & X & Y & A & B). simpl in X, Y.
    destruct X as [<-|[<-|[<-|[]]]], Y as [<-|[<-|[<-|[]]]]; intuition.
  - intros [[A B]|[[A C]|[B C]]];
      [exists a, b | exists a, c | exists b, c]; simpl; tauto.
Qed.

Theorem joint_shapes answers :
  quorum Joint answers <->
    (answers One /\ answers Two) \/
    ((answers One \/ answers Two) /\ answers Three /\ answers Four).
Proof.
  unfold quorum, old, next.
  rewrite (pair One Two Three), (pair One Two Four); try discriminate. tauto.
Qed.

Definition separate (site : slot -> nat) third :=
  site One <> site Two /\ site One <> site third /\ site Two <> site third.

Lemma triple site ready third :
  One <> third -> Two <> third ->
  (forall down, majority [One; Two; third] (remaining site ready down)) <->
  separate site third /\ ready One /\ ready Two /\ ready third.
Proof.
  intros A B. split.
  - intro Q.
    pose proof (proj1 (pair One Two third _ ltac:(discriminate) A B) (Q (site One))) as X.
    pose proof (proj1 (pair One Two third _ ltac:(discriminate) A B) (Q (site Two))) as Y.
    unfold remaining in X, Y. unfold separate. intuition congruence.
  - unfold separate. intros [[S [T U]] [X [Y Z]]] down.
    apply (pair One Two third); try discriminate; auto.
    unfold remaining. destruct (Nat.eq_dec (site One) down),
      (Nat.eq_dec (site Two) down); intuition congruence.
Qed.

Theorem joint_after_any_site site ready :
  (forall down, quorum Joint (remaining site ready down)) <->
  separate site Three /\ separate site Four /\ (forall s, ready s).
Proof.
  pose proof (triple site ready Three ltac:(discriminate) ltac:(discriminate)) as O.
  pose proof (triple site ready Four ltac:(discriminate) ltac:(discriminate)) as N.
  split.
  - intro Q. destruct (proj1 O (fun d => proj1 (Q d))) as [S [A [B C]]].
    destruct (proj1 N (fun d => proj2 (Q d))) as [T [_ [_ D]]].
    split; [exact S|]. split; [exact T|]. now intros [].
  - intros [S [T R]] down. split; [apply O|apply N]; auto.
Qed.

Print Assumptions joint_shapes.
Print Assumptions joint_after_any_site.
End SiteLoss.
