(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String.
From TideGuest Require Import QueueLifetime.
Import ListNotations.

(* One response. Failure is deliberately ambiguous: even the failed action
   may have modified memory. Only the release store makes a used entry visible.
   No notification or control-plane reply is a substitute for that store. *)
Inductive op := Payload | StatusByte | UsedElement | ReleaseIndex.
Inductive outcome := Done | Fault.
Definition schedule := [Payload; StatusByte; UsedElement; ReleaseIndex].
Fixpoint execute (answer : op -> outcome) (ops : list op) : list op * outcome :=
  match ops with [] => ([],Done) | o::rest =>
    match answer o with Fault => ([o],Fault) | Done =>
      let '(attempts,r) := execute answer rest in (o::attempts,r) end end.
Definition good (answer : op -> outcome) := forall o, answer o = Done.
Theorem publish_iff_success answer : snd (execute answer schedule) = Done <-> good answer.
Proof. unfold good,schedule; cbn [execute].
  destruct (answer Payload) eqn:P, (answer StatusByte) eqn:S,
    (answer UsedElement) eqn:E, (answer ReleaseIndex) eqn:I; cbn; split;
    try discriminate; try reflexivity; try (intros _ []; assumption);
    intro H; first [rewrite H in P; discriminate|rewrite H in S; discriminate|
                    rewrite H in E; discriminate|rewrite H in I; discriminate]. Qed.
Theorem attempts_prefix_no_retry answer :
  exists tail, fst (execute answer schedule) ++ tail = schedule /\ NoDup (fst (execute answer schedule)).
Proof. unfold schedule; cbn [execute].
  destruct (answer Payload), (answer StatusByte), (answer UsedElement), (answer ReleaseIndex); cbn;
    first [exists []; split; [reflexivity|] | exists [ReleaseIndex]; split; [reflexivity|] |
           exists [UsedElement;ReleaseIndex]; split; [reflexivity|] |
           exists [StatusByte;UsedElement;ReleaseIndex]; split; [reflexivity|]];
    repeat constructor; simpl; intuition congruence. Qed.
Theorem release_requires_prior_stores answer :
  In ReleaseIndex (fst (execute answer schedule)) ->
  answer Payload = Done /\ answer StatusByte = Done /\ answer UsedElement = Done.
Proof. unfold schedule; cbn [execute]. destruct (answer Payload), (answer StatusByte),
  (answer UsedElement), (answer ReleaseIndex); simpl; intuition congruence. Qed.

(* Calling the first fallible operation arms a permanent latch. Disarming is
   allowed only after the release store and retirement of the exact ticket.
   A synchronous failure or unwind has no continuation on this connection. *)
Inductive latch := Available | Fenced.
Inductive result := Completed | Terminate.
Definition settle (writes : outcome) (retired : bool) : latch * result :=
  match writes,retired with Done,true => (Available,Completed) | _,_ => (Fenced,Terminate) end.
Theorem reusable_only_after_retire answer retired :
  fst (settle (snd (execute answer schedule)) retired) = Available <-> good answer /\ retired = true.
Proof. pose proof (publish_iff_success answer) as H.
  destruct (snd (execute answer schedule)),retired; simpl; intuition congruence. Qed.

(* Link terminal success to the already-proved ticket lifetime. Failed or
   uncertain writes do NOT project to Finish Cancel or to a successful stop. *)
Theorem completed_retires_once limit slots q t after answer history later ev next :
  legal limit slots q (Finish t PublishUsed) after ->
  snd (settle (snd (execute answer schedule)) true) = Completed ->
  good answer /\ (path limit slots after history later -> uses_ticket ev t -> ~legal limit slots later ev next).
Proof. intros retired ok. split.
  - apply publish_iff_success. destruct (snd (execute answer schedule)); [reflexivity|discriminate].
  - eapply finish_excludes_duplicate; exact retired. Qed.

(* Trusted three-token syntax per action: a method call with Rust's ? operator.
   On Err, the remaining operations cannot execute; a release error is not retried. *)
Open Scope string_scope.
Definition call o := match o with Payload=>"sink.payload()?;" | StatusByte=>"sink.status()?;"
| UsedElement=>"sink.element()?;" | ReleaseIndex=>"sink.release()?;" end.
Fixpoint rust ops := match ops with nil=>"Ok(())" | cons o rest=>call o ++ " " ++ rust rest end.
Definition program := "{ " ++ rust schedule ++ " }".

(* Connection loss drops the synchronous process's mappings, but never sends
   a stop acknowledgement. Normal unmap is a distinct, successful operation. *)
Inductive session := NoMap | IdlePin | WritingPin | TerminalPin.
Inductive command := AttachMap | BeginWrite | EndWrite (writes : outcome) (retired : bool) | StopMap.
Inductive binding : session -> command -> session -> Prop :=
| attach_map : binding NoMap AttachMap IdlePin
| begin_write : binding IdlePin BeginWrite WritingPin
| end_write w r : binding WritingPin (EndWrite w r)
    (match fst (settle w r) with Available=>IdlePin | Fenced=>TerminalPin end)
| stop_map : binding IdlePin StopMap NoMap.
Theorem ack_requires_idle st st' : binding st StopMap st' -> st = IdlePin /\ st' = NoMap.
Proof. intro H; inversion H; auto. Qed.
Theorem failed_cut_is_terminal w r st' : (w = Fault \/ r = false) ->
  binding WritingPin (EndWrite w r) st' -> st' = TerminalPin /\ forall c n, ~binding st' c n.
Proof. intros bad run; inversion run; subst; destruct w,r; simpl in *; try (destruct bad; discriminate). all: split; [reflexivity|intros c n H; inversion H]. Qed.

(* Protect the *whole* synchronous poll/prepare/publish/retire call, including
   unwind while the call is running. A refused entry never calls the worker. *)
Inductive instruction := CheckEntry | Arm | Work | Disarm.
Definition guard_code := [CheckEntry;Arm;Work;Disarm].
Record observation := O { guard_state : latch; ran : bool; returned_ok : bool }.
Fixpoint interpret ops l invoked w := match ops with
| [] => O l invoked true
| CheckEntry::rest => match l with Fenced=>O Fenced invoked false | Available=>interpret rest l invoked w end
| Arm::rest => interpret rest Fenced invoked w
| Work::rest => match w with Done=>interpret rest l true w | Fault=>O l true false end
| Disarm::rest => interpret rest Available invoked w end.
Theorem guard_exact l w : interpret guard_code l false w =
  match l,w with Fenced,_=>O Fenced false false | Available,Fault=>O Fenced true false
                 | Available,Done=>O Available true true end.
Proof. destruct l,w; reflexivity. Qed.
Theorem guard_returns_only_settled answer retired :
  let writes := snd (execute answer schedule) in
  let w := match snd (settle writes retired) with Completed=>Done | Terminate=>Fault end in
  returned_ok (interpret guard_code Available false w) = true <-> good answer /\ retired=true.
Proof. intros writes w. unfold w,writes. rewrite guard_exact. pose proof (publish_iff_success answer) as H.
  destruct (snd (execute answer schedule)),retired; simpl; intuition congruence. Qed.
Definition instr_text instr := match instr with
| CheckEntry=>"if *fenced { return Err(closed()); }" | Arm=>"*fenced = true;"
| Work=>"let value = work()?;" | Disarm=>"*fenced = false;" end.
Fixpoint print_guard ops := match ops with nil=>"Ok(value)" | instr::rest=>instr_text instr ++ " " ++ print_guard rest end.
Definition rust_guard := "{ " ++ print_guard guard_code ++ " }".
