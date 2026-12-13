(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
(* Current means identity of the installed map AND its still-live root.
   Stop and elapsed delay are observations at the dispatch cut. *)
Inductive check := Current | Running | Due | Fits.
Definition required := [Current;Running;Due;Fits].
Definition allowed (holds:check->bool) := forallb holds required.
Theorem dispatch_exact h : allowed h=true <-> forall c,h c=true.
Proof. unfold allowed; rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
(* Completion may observe a different owner cut. No failed receipt can survive
   a stop or a map change. On success remove the head, not a byte credit. *)
Inductive next := Discard | Rotate | Consume.
Definition settle (current stopped failed:bool) := if current && negb stopped then if failed then Rotate else Consume else Discard.
Definition advance {A} (x:A) (rest:list A) n := match n with Discard=>[] | Rotate=>rest++[x] | Consume=>rest end.
Theorem stale_completion {A} (x:A) rest s f : advance x rest (settle false s f)=[].
Proof. reflexivity. Qed.
Theorem stopped_completion {A} (x:A) rest c f : advance x rest (settle c true f)=[].
Proof. destruct c;reflexivity. Qed.
Theorem retry_bound {A} (x:A) rest c s f : List.length (advance x rest (settle c s f))<=S(List.length rest).
Proof. destruct (settle c s f);cbn;try rewrite length_app;cbn;lia. Qed.

(* The local installed map supplies a finite ordered set of pack starts.
   Record a failed initial upload by its start, without taking any pin.
   Only one current installed receipt can be reconstructed per dispatch. *)
Definition remember (first : nat) starts :=
  if existsb (Nat.eqb first) starts then starts else first :: starts.

Theorem remembers_every_failed_start first starts : In first (remember first starts).
Proof.
  unfold remember. destruct (existsb (Nat.eqb first) starts) eqn:E; [|now left].
  apply existsb_exists in E. destruct E as [pos [H E]]. now apply Nat.eqb_eq in E; subst.
Qed.

Theorem remember_only_installed map first starts :
  In first map -> incl starts map -> incl (remember first starts) map.
Proof.
  unfold remember, incl. intros First Old pos. destruct (existsb (Nat.eqb first) starts).
  - apply Old.
  - intros [-> | Rest]; auto.
Qed.

(* Representation invariant: no duplicate starts, and every start belongs to
   the exact cut's map. Hence even a total outage cannot outgrow that map. *)
Theorem remember_no_duplicates first starts :
  NoDup starts -> NoDup (remember first starts).
Proof.
  unfold remember. intros ND. destruct (existsb (Nat.eqb first) starts) eqn:E; [assumption|].
  constructor; [|assumption]. intro InFirst.
  assert (existsb (Nat.eqb first) starts = true) by
    (apply existsb_exists; exists first; now rewrite Nat.eqb_refl).
  congruence.
Qed.

Theorem pending_bound map first starts :
  In first map -> incl starts map -> NoDup starts ->
  List.length (remember first starts) <= List.length map.
Proof. intros. apply NoDup_incl_length; [apply remember_no_duplicates | apply remember_only_installed]; assumption. Qed.

Definition settle_starts first starts n :=
  match n with Discard => [] | Rotate => starts | Consume => remove Nat.eq_dec first starts end.

Theorem settled_current_failure_keeps_every_start first starts :
  settle_starts first starts (settle true false true) = starts.
Proof. reflexivity. Qed.

Theorem settled_success_removes_only_attempt first starts pos :
  In pos (settle_starts first starts (settle true false false)) <-> In pos starts /\ pos <> first.
Proof. cbn. split; [apply in_remove | intros [H N]; now apply in_in_remove]. Qed.

Theorem settled_changed_cut_discards_all first starts s f :
  settle_starts first starts (settle false s f) = [].
Proof. reflexivity. Qed.

(* The runtime takes the least pending start above the last attempt; if there
   is none, it wraps. The list is the ascending BTreeSet enumeration. *)
Definition next_start after starts :=
  match find (fun pos => after <? pos) starts with
  | Some pos => Some pos
  | None => hd_error starts
  end.

Theorem picked_start_is_pending after starts first :
  next_start after starts = Some first -> In first starts.
Proof.
  unfold next_start. destruct (find (fun pos => after <? pos) starts) eqn:E.
  - intros [= <-]. now apply find_some in E as [].
  - destruct starts; cbn; intros [= <-]; now left.
Qed.
Local Open Scope string_scope.
Definition rustcheck c := match c with Current=>"current"|Running=>"!stopped"|Due=>"due"|Fits=>"count <= limit" end.
Set Printing Width 1000000.
Redirect "retry_dispatch" Eval vm_compute in (concat " && " (map rustcheck required)).
Definition name n:= match n with Discard=>"RetryNext::Discard"|Rotate=>"RetryNext::Rotate"|Consume=>"RetryNext::Consume" end.
Definition branches:= "if !current || stopped { " ++ name(settle false false true) ++ " } else if failed { " ++ name(settle true false true) ++ " } else { " ++ name(settle true false false) ++ " }".
Redirect "retry_settle" Eval vm_compute in branches.

(* Follow installs the verified local view before dispatch can see a first
   upload. The current observation is both the installed map identity and
   the writer's exact live cut; initial attempts bypass only the retry timer. *)
Definition follow_dispatch initial current running due fits :=
  allowed (fun c => match c with
    | Current => current | Running => running | Due => initial || due | Fits => fits
    end).
Theorem initial_requires_installed_current_cut running due fits :
  follow_dispatch true false running due fits = false.
Proof. reflexivity. Qed.
Theorem initial_requires_running_and_fits current running due fits :
  follow_dispatch true current running due fits = true ->
  current = true /\ running = true /\ fits = true.
Proof. unfold follow_dispatch, allowed, required; simpl; rewrite !andb_true_iff; tauto. Qed.
Theorem initial_dispatch_does_not_wait_for_retry current running fits :
  follow_dispatch true current running false fits = follow_dispatch true current running true fits.
Proof. reflexivity. Qed.

(* A later root invalidates both the untried suffix and failed starts.
   Completion can clear them or continue locally; it cannot install a map. *)
Definition remaining_initial (cursor : option nat) n := match n with Discard => None | _ => cursor end.
Theorem stale_initial_clears_work first cursor pending stopped failed :
  (remaining_initial cursor (settle false stopped failed),
   settle_starts first pending (settle false stopped failed)) = (None, []).
Proof. reflexivity. Qed.

(* The cancellable transport can continue only while it has not observed
   stop or loss of the exact installed cut. Abandonment does not recall a
   conditional PUT that may already have reached the service. *)
Definition transport_allowed current stopped := current && negb stopped.
Theorem superseded_transport_cannot_continue stopped :
  transport_allowed false stopped = false.
Proof. reflexivity. Qed.
Theorem transport_requires_current_and_running current stopped :
  transport_allowed current stopped = true -> current = true /\ stopped = false.
Proof. unfold transport_allowed; rewrite andb_true_iff, negb_true_iff; auto. Qed.
Definition may_have_put (sent : bool) (_ : bool) := sent.
Theorem cancellation_does_not_recall_a_put stopped : may_have_put true stopped = true.
Proof. reflexivity. Qed.

(* Each full pass visits exact installed starts. A small set represents
   every failed start, or overflow requests another complete pass. *)
Definition pending_limit : nat := 8.
Definition scan_failure first starts (overflow : bool) :=
  if overflow then ([], true)
  else if Nat.ltb (List.length starts) pending_limit then (remember first starts, false)
  else ([], true).

Lemma remember_length first starts : List.length (remember first starts) <= S (List.length starts).
Proof. unfold remember. destruct (existsb (Nat.eqb first) starts); cbn; lia. Qed.

Theorem scan_index_is_bounded first starts overflow :
  List.length (fst (scan_failure first starts overflow)) <= pending_limit.
Proof.
  unfold scan_failure. destruct overflow; [cbn; lia|].
  destruct (Nat.ltb (List.length starts) pending_limit) eqn:E; [|cbn; lia].
  apply Nat.ltb_lt in E. cbn. pose proof (remember_length first starts). lia.
Qed.

Definition covered pos (work : list nat * bool) := In pos (fst work) \/ snd work = true.

Theorem scan_does_not_forget_failure first starts overflow pos :
  pos = first \/ covered pos (starts, overflow) -> covered pos (scan_failure first starts overflow).
Proof.
  unfold scan_failure, covered. destruct overflow; [cbn; auto|].
  destruct (Nat.ltb (List.length starts) pending_limit); [|cbn; auto].
  cbn. intros [-> | [H | H]]; try discriminate.
  - left. apply remembers_every_failed_start.
  - left. unfold remember. destruct (existsb (Nat.eqb first) starts); auto. now right.
Qed.

Definition finish_scan (head : nat) (work : list nat * bool) : option nat * list nat :=
  if snd work then (Some head, []) else (None, fst work).

Theorem finish_keeps_failed_work head work pos :
  covered pos work -> fst (finish_scan head work) = Some head \/ In pos (snd (finish_scan head work)).
Proof. destruct work as [starts [|]]; cbn; [auto|intros [H|H]; [now right|discriminate]]. Qed.

Redirect "retry_pending_limit" Eval vm_compute in (if Nat.eqb pending_limit 8 then "8" else "unexpected limit").
Print Assumptions scan_index_is_bounded.
Print Assumptions scan_does_not_forget_failure.
Print Assumptions finish_keeps_failed_work.
