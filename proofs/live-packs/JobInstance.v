(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Strings.String.
(* Framing and uid admission precede this cut. [same] is byte equality of the
   submitted and serving instance IDs. Distinct attachments must have distinct
   IDs; randomness, OS credentials and endpoint lifetime are trusted inputs. *)
Inductive op := Observe | Pause | Resume | Cancel.
Definition changes o := match o with Observe=>false|_=>true end.
Definition stale o same := changes o && negb same.
Definition dispatch o same (current:bool*bool) :=
  if stale o same then current else match o with
  | Observe=>current | Pause=>(true,snd current) | Resume=>(false,snd current)
  | Cancel=>(true,false) end.
Theorem other_instance_never_changes o current : dispatch o false current=current.
Proof. destruct o;reflexivity. Qed.
Theorem observation_is_inert same current : dispatch Observe same current=current.
Proof. destruct same;reflexivity. Qed.
Theorem cancel_pauses_and_drops_current_work current : dispatch Cancel true current=(true,false).
Proof. reflexivity. Qed.
(* Emit exactly the two-input truth table for the gate in serve_one. *)
Local Open Scope string_scope.
Definition rust (b:bool) := if b then "true" else "false".
Definition guard := "match (a != Action::Status, q[16..] == token[..]) { (false,false) => " ++ rust (stale Observe false) ++ ", (false,true) => " ++ rust (stale Observe true) ++ ", (true,false) => " ++ rust (stale Pause false) ++ ", (true,true) => " ++ rust (stale Pause true) ++ " }".
Set Printing Width 1000000.
Redirect "instance_guard" Eval vm_compute in guard.

(* The launcher prepares this attachment's control before START_DEV but does
   not give it to the socket server until the kernel confirms serving. An
   accepted connection without a bound control gets no command dispatch.
   The serving callback, one-shot synchronized publication and the server's
   use of only this control are refinement assumptions. *)
Inductive startup := Starting | Serving | Refused.
Definition binding {A} (stage : startup) (control : A) : option A :=
  match stage with Serving => Some control | _ => None end.
Definition dispatch_request {A B} (control : option A) (request : A -> B) :=
  match control with None => None | Some c => Some (request c) end.

Theorem unserved_endpoint_cannot_dispatch A B stage (control : A) (request : A -> B) :
  stage <> Serving -> dispatch_request (binding stage control) request = None.
Proof. destruct stage; try reflexivity; contradiction. Qed.

Theorem serving_uses_only_bound_control A B (control : A) (request : A -> B) :
  dispatch_request (binding Serving control) request = Some (request control).
Proof. reflexivity. Qed.

(* Linux cleanup is confined to the private socket parent. A stable per-name
   guard must be held before inspecting, linking or removing names. The
   witness is a second hard link to the same socket inode, never a PID or an
   unverified pathname. All participating launchers hold the guard for their
   listener's entire lifetime. Cooperating same-UID callers do not delete the
   guard directory or replace paths while it is held. *)
Inductive public_entry := Absent | ExactWitness | OtherEntry.
Inductive action := Refuse | Bind | Replace.
Definition choose (guard : bool) (entry : public_entry) : action :=
  if guard then match entry with Absent => Bind | ExactWitness => Replace
                                | OtherEntry => Refuse end
  else Refuse.

Theorem no_guard_no_replacement entry : choose false entry = Refuse.
Proof. reflexivity. Qed.
Theorem foreign_entry_is_never_replaced guard : choose guard OtherEntry = Refuse.
Proof. destruct guard; reflexivity. Qed.
Theorem replace_only_attested guard entry :
  choose guard entry = Replace -> guard = true /\ entry = ExactWitness.
Proof. destruct guard, entry; simpl; try discriminate; auto. Qed.
Theorem dead_owner_allows_replacement : choose true ExactWitness = Replace.
Proof. reflexivity. Qed.

(* PID, instance and owner lock have already admitted the request. A fenced
   owner can only report its last confirmed generation, with no reuse grant.
   A successful observation does not revalidate the uncertain publication. *)
Inductive access := ReadFenced | Continue | Reject.
Definition fenced_access fenced changes :=
  if fenced : bool then if changes : bool then Reject else ReadFenced else Continue.

Theorem fenced_mutation_refused : fenced_access true true = Reject.
Proof. reflexivity. Qed.

Theorem fenced_observation_only : fenced_access true false = ReadFenced.
Proof. reflexivity. Qed.

Lemma refuse_fenced_exact fenced edit :
  (fenced_access fenced edit = Reject <-> andb fenced edit = true).
Proof. destruct fenced, edit; simpl; split; congruence. Qed.

Redirect "job_fence" Eval vm_compute in "fenced && action != NodeJobAction::Status".
