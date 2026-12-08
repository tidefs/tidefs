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

(* Overflow omits optional retry custody, not the initial attempt or the
   local pack receipt. An in-flight retry returns at most its own slot. *)
Definition admit_retry cap {A} (x : A) queued :=
  if List.length queued <? cap then queued ++ [x] else queued.

Theorem admit_retry_bound cap {A} (x : A) queued :
  List.length queued <= cap -> List.length (admit_retry cap x queued) <= cap.
Proof.
  unfold admit_retry. intro Fits. destruct (List.length queued <? cap) eqn:Room; [|exact Fits].
  apply Nat.ltb_lt in Room. rewrite length_app. cbn. lia.
Qed.

Theorem full_queue_keeps_earlier_retries cap {A} (x : A) queued :
  List.length queued = cap -> admit_retry cap x queued = queued.
Proof. unfold admit_retry. intros ->. now rewrite Nat.ltb_irrefl. Qed.
Local Open Scope string_scope.
Definition rustcheck c := match c with Current=>"current"|Running=>"!stopped"|Due=>"due"|Fits=>"count <= limit" end.
Set Printing Width 1000000.
Redirect "retry_dispatch" Eval vm_compute in (concat " && " (map rustcheck required)).
Definition name n:= match n with Discard=>"RetryNext::Discard"|Rotate=>"RetryNext::Rotate"|Consume=>"RetryNext::Consume" end.
Definition branches:= "if !current || stopped { " ++ name(settle false false true) ++ " } else if failed { " ++ name(settle true false true) ++ " } else { " ++ name(settle true false false) ++ " }".
Redirect "retry_settle" Eval vm_compute in branches.
