(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* One selected view, scenario and fixed candidate roster. A row is one
   possible owner and takeover plan, not a live writer grant. The authority
   and funding tests apply to the entire plan, including needed voters. *)
Record route := Route {
  can_take_over : bool;
  funded : bool;
  unreachable : loss
}.
Definition blocked cut r := union_loss cut (unreachable r).
Definition usable cut path r := complete path (blocked cut r).
Definition viable cut common private_path r :=
  can_take_over r && funded r && usable cut common r && usable cut private_path r.
Definition possible cut common private_path :=
  existsb (viable cut common private_path).

(* A summary has one bit per row in the same order. Intersect before
   reducing to a single success bit. Neither input path can be empty. *)
Definition summary cut path roster := map (usable cut path) roster.
Theorem join_summaries cut left right roster :
  left <> [] -> right <> [] ->
  summary cut (left ++ right) roster =
    map (fun p => fst p && snd p)
        (combine (summary cut left roster) (summary cut right roster)).
Proof.
  intros L R. unfold summary. induction roster as [|r rest IH]; [reflexivity|].
  simpl. rewrite IH. f_equal. unfold usable, complete.
  rewrite forallb_app. destruct left, right; try contradiction; reflexivity.
Qed.

Lemma accessible_survives cut r path :
  usable cut path r = true -> complete path cut = true.
Proof.
  unfold usable, complete. rewrite !andb_true_iff, !forallb_forall.
  intros [N H]. split; [exact N|]. intros d D. specialize (H d D).
  unfold survives in *. rewrite andb_true_iff in H |- *.
  destruct H as [K R]. split; [exact K|].
  eapply larger_loss_covers_subsets_for_shard_count; [|exact R].
  unfold covers_on, blocked, union_loss. apply forallb_forall.
  intros t _. destruct (cut (member t)); reflexivity.
Qed.

Theorem one_route_for_the_whole_view cut common private_path roster :
  possible cut common private_path roster = true ->
  complete common cut = true /\ complete private_path cut = true /\
  exists r, In r roster /\ can_take_over r = true /\ funded r = true /\
    usable cut common r = true /\ usable cut private_path r = true.
Proof.
  unfold possible. rewrite existsb_exists. intros [r [Member Ok]].
  unfold viable in Ok. rewrite !andb_true_iff in Ok.
  destruct Ok as [[[A F] C] P].
  split; [exact (accessible_survives _ _ _ C)|].
  split; [exact (accessible_survives _ _ _ P)|].
  exists r. auto.
Qed.

(* Sites 0 and 1 retain voter contact but cannot exchange stored bytes.
   Site 2 is lost. Each dependency survives at one eligible candidate. *)
Definition down := by_members [2].
Definition locator := [Dep 1 [Target 0 0; Target 0 2]].
Definition body := [Dep 1 [Target 0 1; Target 0 2]].
Definition apart := [Route true true (by_members [1]); Route true true (by_members [0])].
Example separate_success_is_unsound :
  summary down locator apart = [true; false] /\
  summary down body apart = [false; true] /\
  possible down locator body apart = false.
Proof. repeat split; reflexivity. Qed.

Example restoring_a_route_still_needs_replay_room :
  possible down locator body [Route true false (by_members [])] = false /\
  possible down locator body [Route true true (by_members [])] = true.
Proof. split; reflexivity. Qed.

Print Assumptions join_summaries.
Print Assumptions one_route_for_the_whole_view.

Module LocalSync.
(* One funded plan in one authority epoch. Facts name exact versions.
   Rules are the allowed local steps, not choices from incompatible plans.
   Established facts stay valid for this attempt. Execution and durable
   confirmation are separate from existence of a dependency order. *)
Record rule := Rule { needs : list nat; gives : nat }.
Definition has (known : list nat) n :=
  if in_dec Nat.eq_dec n known then true else false.
Definition ready known r := forallb (has known) (needs r).
Definition closed rules known :=
  forallb (fun r => negb (ready known r) || has known (gives r)) rules.

(* A trace may revisit a rule after another prerequisite becomes known.
   A premature visit produces nothing, even on a cycle. *)
Fixpoint run steps (known : list nat) :=
  match steps with
  | [] => known
  | r :: rest => run rest (if ready known r then gives r :: known else known)
  end.
Definition reachable rules initial n :=
  exists steps, incl steps rules /\ In n (run steps initial).

Lemma has_spec known n : has known n = true <-> In n known.
Proof. unfold has. destruct (in_dec Nat.eq_dec n known); intuition discriminate. Qed.

Lemma keeps_initial steps known : incl known (run steps known).
Proof.
  revert known. induction steps as [|r rest IH]; intros known x H; simpl.
  - exact H.
  - apply IH. destruct (ready known r); simpl; auto.
Qed.

Lemma stays_inside rules final steps known :
  closed rules final = true -> incl steps rules -> incl known final ->
  incl (run steps known) final.
Proof.
  intros C. unfold closed in C. rewrite forallb_forall in C.
  revert known. induction steps as [|r rest IH]; intros known allowed sub; simpl.
  - exact sub.
  - apply IH; [intros a H; apply allowed; right; exact H |].
    destruct (ready known r) eqn:E; [|exact sub].
    assert (R : ready final r = true).
    { unfold ready in *. rewrite forallb_forall in E |- *.
      intros a H. apply has_spec, sub, has_spec, E, H. }
    specialize (C r (allowed r (or_introl eq_refl))).
    rewrite R in C. simpl in C. apply has_spec in C.
    intros a [<-|H]; auto.
Qed.

(* A positive answer needs only the trace. Absence also needs closure:
   no other order, even with repeated visits, can add a missing fact. *)
Theorem closed_trace_exact rules initial steps n :
  incl steps rules -> closed rules (run steps initial) = true ->
  (has (run steps initial) n = true <-> reachable rules initial n).
Proof.
  intros allowed C. rewrite has_spec. split.
  - intro H. exists steps. auto.
  - intros [other [A H]].
    exact (stays_inside rules _ other _ C A (keeps_initial steps initial) n H).
Qed.

(* 0: local file data, 1: common selector, 2: local sync, 3: grant.
   Waiting for sync to select its own prerequisite cannot start. A separate
   funded selector under the grant can break the cycle, but order matters. *)
Definition reply := Rule [0; 1] 2.
Definition circular := Rule [2] 1.
Definition own_selector := Rule [3] 1.
Example no_mutual_credit : ~reachable [reply; circular] [0] 2.
Proof.
  rewrite <- (closed_trace_exact [reply; circular] [0] [] 2);
    [discriminate | intros x H; inversion H | reflexivity].
Qed.
Example a_single_pass_can_miss :
  let rules := [reply; own_selector] in
  let initial := [0; 3] in
  has (run rules initial) 2 = false /\ closed rules (run rules initial) = false /\
  has (run (rules ++ [reply]) initial) 2 = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions closed_trace_exact.
Print Assumptions no_mutual_credit.
End LocalSync.
