(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations.
Import ListNotations.
(* One authenticated scope/leaf; hist is the latest consumed attempt and its
   immutable intention/outcome. The table changes independently through recall,
   return and other holders' requests. A receipt alone is not current authority. *)
Record hist := Hist { high:nat; intent:mode; ticket_out:option grant }.
Inductive answer := Granted (t:grant) | Busy | Stale.
Definition same_mode a b := match a,b with Read,Read | Write,Write => true | _,_ => false end.
Definition live b who t := existsb (fun r => exact who (serial t) r && negb (closing r)) (rows b).
Definition cached h b who n m := if (n =? high h) && same_mode m (intent h) then
 match ticket_out h with None=>Busy | Some t=>if live b who t then Granted t else Stale end else Stale.
Record result := Res { ledger:hist; table:book; reply:answer }.
Definition attempt b who h n m queued := if n =? S (high h) then
 match (if queued:bool then None else acquire b who m) with
 | Some (b',t)=>Res (Hist n m (Some t)) b' (Granted t)
 | None=>Res (Hist n m None) b Busy end else Res h b (cached h b who n m).
Theorem old_attempt_never_issues b who h n m queued : n<=high h ->
 ledger (attempt b who h n m queued)=h /\ table (attempt b who h n m queued)=b.
Proof. intro H. unfold attempt. destruct (Nat.eqb_spec n (S (high h))); simpl; intuition lia. Qed.
Theorem retry_grant_requires_live_row b who h n m queued t : n<=high h ->
 reply (attempt b who h n m queued)=Granted t -> exists r, In r (rows b) /\
 owner r=who /\ serial(issued r)=serial t /\ closing r=false.
Proof. intros H. unfold attempt. destruct (Nat.eqb_spec n (S (high h))); [lia|]. simpl. unfold cached.
 destruct (_ && _); [|discriminate]. destruct (ticket_out h) as [g|]; [|discriminate].
 destruct (live b who g) eqn:E; [|discriminate]. intros [= <-]. unfold live in E.
 apply existsb_exists in E as (r & I & M). apply andb_true_iff in M as [K C].
 unfold exact in K. apply andb_true_iff in K as [A B]. apply Nat.eqb_eq in A,B. apply negb_true_iff in C.
 exists r; intuition congruence. Qed.
Theorem try_respects_exclusion b who h n m queued : safe (rows b) ->
 safe (rows (table (attempt b who h n m queued))).
Proof. intro H. unfold attempt. destruct (_ =? _); [|exact H]. destruct queued; [exact H|].
 pose proof (safe_step b (Acquire who m) H) as K. simpl in K. destruct (acquire b who m) as [[b' t]|]; assumption. Qed.

(* The operator-facing acquisition probes reuse one attempt. A route may be
   lost without a decision, even if a voter accepted the request. The
   transport error identifies no grant (nor does it prove one is absent).
   A decisive answer here is an already validated reply from the voter RPC. *)
Inductive route_observation := LostRoute (cause:nat) | TerminalError (cause:nat)
                            | Validated (decision:answer).
Inductive acquisition := Unconfirmed | Fatal (cause:nat) | Confirmed (decision:answer).
Fixpoint observe_acquisition observations :=
  match observations with
  | [] => Unconfirmed
  | LostRoute _ :: rest => observe_acquisition rest
  | TerminalError cause :: _ => Fatal cause
  | Validated decision :: _ => Confirmed decision
  end.

Theorem exhausted_routes_are_unconfirmed causes :
  observe_acquisition (map LostRoute causes) = Unconfirmed.
Proof. induction causes; simpl; auto. Qed.

Theorem lost_routes_do_not_mask_a_decision causes result tail :
  observe_acquisition (map LostRoute causes ++ Validated result :: tail) = Confirmed result.
Proof. induction causes; simpl; auto. Qed.

Theorem lost_routes_do_not_mask_a_terminal_error causes error tail :
  observe_acquisition (map LostRoute causes ++ TerminalError error :: tail) = Fatal error.
Proof. induction causes; simpl; auto. Qed.

Theorem confirmed_acquisition_has_validated_reply observations result :
  observe_acquisition observations = Confirmed result -> In (Validated result) observations.
Proof.
  induction observations as [|[cause|cause|decision] rest IH]; simpl; try discriminate.
  - intros H. right. now apply IH.
  - intros [= ->]. now left.
Qed.

(* An independent reservation view can identify the unused direct writer's
   grant after lost replies. An empty view cannot decide an in-flight try.
   The same live activation must never have reached the carrier. *)
Definition unused_writer_candidate live unused authenticated fresh exact_writer (row : option nat) :=
  if live && unused && authenticated && fresh && exact_writer then row else None.

Theorem unused_writer_candidate_requires_exact_live_scope live unused authenticated fresh exact_writer row g :
  unused_writer_candidate live unused authenticated fresh exact_writer row = Some g ->
  live = true /\ unused = true /\ authenticated = true /\ fresh = true /\
  exact_writer = true /\ row = Some g.
Proof. destruct live, unused, authenticated, fresh, exact_writer; simpl; intuition discriminate. Qed.

Theorem missing_unused_writer_row_is_not_a_release live unused authenticated fresh exact_writer :
  unused_writer_candidate live unused authenticated fresh exact_writer None = None.
Proof. unfold unused_writer_candidate. now destruct (live && unused && authenticated && fresh && exact_writer). Qed.

Theorem recalling_unused_grant_allows_return_and_excludes_late_offer t events op id :
  0 < serial t ->
  let closed := recall Holder.initial (serial t) in
  can_return closed (serial t) = true /\
  begin_use (run (Offer t :: events) closed) (serial t) op id = None.
Proof.
  intros P closed. assert (R : can_return closed (serial t) = true).
  { apply return_exact. unfold closed, recall, Holder.initial, settle; simpl. repeat split; try exact I; lia. }
  split; [exact R|]. exact (no_resurrection closed (serial t) (Offer t :: events) (serial t) op id R (Nat.le_refl _)).
Qed.

(* A block client runs this classification before sending the RPC. A TLS
   rejection cannot supply a reply, and a validated Busy or Stale reply
   keeps its original meaning instead of being treated as another miss. *)
Definition block_tls_observation (authenticated : bool) cause reply :=
  if authenticated then reply else LostRoute cause.

Theorem rejected_block_tls_route_cannot_decide cause reply rest :
  observe_acquisition (block_tls_observation false cause reply :: rest) =
  observe_acquisition rest.
Proof. reflexivity. Qed.

Theorem authenticated_block_route_keeps_decision cause decision rest :
  observe_acquisition (block_tls_observation true cause (Validated decision) :: rest) =
  Confirmed decision.
Proof. reflexivity. Qed.

(* An unknown reply is not a new activation. When the exact reader attempt
   already ran, retries retain the result's table and sequence even as other
   holders arrive or leave. In particular a decided Busy never issues later. *)
Theorem exact_reader_retry_cannot_issue b who n saved queued :
  table (attempt b who (Hist n Read saved) n Read queued) = b /\
  ledger (attempt b who (Hist n Read saved) n Read queued) = Hist n Read saved.
Proof. pose proof (old_attempt_never_issues b who (Hist n Read saved) n Read queued (Nat.le_refl n)); tauto. Qed.

Theorem exact_busy_reader_retry_stays_busy b who n queued :
  reply (attempt b who (Hist n Read None) n Read queued) = Busy.
Proof.
  unfold attempt, cached; simpl.
  assert (E : (n =? S n) = false) by (apply Nat.eqb_neq; lia).
  now rewrite E, Nat.eqb_refl.
Qed.
