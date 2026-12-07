(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Import ListNotations.
Inductive key := Ring | Polls | Queues | Other.
Inductive action := Enable | ReadPolls | ReadQueues | Duplicate | Unknown.
Definition choose k (p q:bool) := match k with
 | Ring=>Enable | Polls=>if p then Duplicate else ReadPolls
 | Queues=>if q then Duplicate else ReadQueues | Other=>Unknown end.
Record config := C { direct:bool; polls:option N; queues:option N }.
Definition seen {A} (x:option A) := match x with Some _=>true|None=>false end.
Section Args.
 Context {word:Type} (name:word->key) (poll_count queue_count:word->option N).
 (* Numeric decoders include the respective machine and queue limits. Neither
    a flag read as an operand nor a bare number is skipped or rescanned. *)
 Fixpoint scan ws c {struct ws} : option config := match ws with
 | []=>Some c | w::tl=>match choose (name w) (seen (polls c)) (seen (queues c)) with
   | Enable=>scan tl (C true (polls c) (queues c))
   | ReadPolls=>match tl with v::rest=>match poll_count v with
     | Some n=>scan rest (C (direct c) (Some n) (queues c))|None=>None end|_=>None end
   | ReadQueues=>match tl with v::rest=>match queue_count v with
     | Some n=>scan rest (C (direct c) (polls c) (Some n))|None=>None end|_=>None end
   | _=>None end end.
 (* Independent grammar for a complete command line, including its values. *)
 Inductive accepts : list word -> config -> config -> Prop :=
 | empty c : accepts [] c c
 | ring w tl c f : name w=Ring -> accepts tl (C true (polls c) (queues c)) f -> accepts (w::tl) c f
 | poll w v tl c f n : name w=Polls -> polls c=None -> poll_count v=Some n ->
   accepts tl (C (direct c) (Some n) (queues c)) f -> accepts (w::v::tl) c f
 | queue w v tl c f n : name w=Queues -> queues c=None -> queue_count v=Some n ->
   accepts tl (C (direct c) (polls c) (Some n)) f -> accepts (w::v::tl) c f.
 Theorem scan_sound : forall ws c f, scan ws c=Some f -> accepts ws c f.
 Proof.
  fix IH 1. intros [|w tl] c f; cbn [scan]; [intros [= ->];constructor|].
  destruct (name w) eqn:K; cbn [choose].
  - intro H; apply ring; [exact K|now apply IH].
  - destruct (polls c) eqn:P; [discriminate|]. destruct tl as [|v rest]; [discriminate|].
    cbn [seen]; destruct (poll_count v) eqn:V; [|discriminate]. intro H; eapply poll; eauto.
  - destruct (queues c) eqn:Q; [discriminate|]. destruct tl as [|v rest]; [discriminate|].
    cbn [seen]; destruct (queue_count v) eqn:V; [|discriminate]. intro H; eapply queue; eauto.
  - discriminate.
 Qed.
 Theorem scan_exact ws c f : scan ws c=Some f <-> accepts ws c f.
 Proof.
  split; [apply scan_sound|]. induction 1; cbn [scan]; try rewrite H; cbn [choose];
   try rewrite H0; cbn [seen]; try rewrite H1; assumption || reflexivity.
 Qed.
End Args.
