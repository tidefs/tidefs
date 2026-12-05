(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One synchronous prepared write. The caller owns a locked member and a
   binding that never changes. Keep syscall observations separate from media
   truth: failure may hide a completed write or fence. No recovery rule here
   interprets an error as evidence of absent bytes. *)
From Coq Require Import Lists.List Bool.Bool.
Require FrameJoin.
Import ListNotations.

Inductive call := WriterCheck | Write | Sync | Readback | Verify | Compare.
Inductive instruction := Try (p:call) | Quarantine | Advance | Release.
Definition program := [Try WriterCheck; Quarantine; Try Write; Try Sync;
                       Try Readback; Try Verify; Try Compare; Advance; Release].
Section Producer.
Context {frame reference:Type}.
Local Notation command := (@FrameJoin.command frame reference).
Local Notation event := (@FrameJoin.event frame reference).
Variable c : command.
Variable frame_eq : forall x y:frame, {x=y}+{x<>y}.
Definition same x y := if frame_eq x y then true else false.
(* Optional values are the reported success/failure of the primitive, not
   restrictions on the physical fate of a failed operation. *)
Record replies := Env { owner:bool; write_ok:frame->bool; sync_ok:bool;
                        read_at:option frame; verify_ref:reference->frame->bool }.
Variable env : replies.
Inductive observation := TriedOwner (ok:bool) | Sent (bytes:frame) (ok:bool)
  | Synced (ok:bool) | ReadResult (bytes:option frame) | Checked (seen:frame) (ok:bool)
  | Compared (seen:frame) (ok:bool).
Inductive reply := Failed (p:call) | Confirmed (target:command).
Record output := Out { result:reply; quarantined:bool; next:nat; log:list observation }.
Definition end_offset := FrameJoin.extent (FrameJoin.dest c) + 4096.
Definition permitted q := negb q && owner env.
Definition attempted p buf q : observation := match p with
  | WriterCheck => TriedOwner (permitted q) | Write => Sent buf (write_ok env buf)
  | Sync => Synced (sync_ok env) | Readback => ReadResult (read_at env)
  | Verify => Checked buf (verify_ref env (FrameJoin.expected c) buf)
  | Compare => Compared buf (same buf (FrameJoin.image c)) end.
Definition succeeded o := match o with TriedOwner ok | Sent _ ok | Synced ok | Checked _ ok | Compared _ ok => ok
  | ReadResult (Some _) => true | ReadResult None => false end.
(* Semantics of the restricted Rust block: ? propagates the first error;
   a successful read_exact_at replaces the byte buffer. Log is newest first. *)
Fixpoint execute (code:list instruction) (buf:frame) (q:bool) (n:nat) (h:list observation) : output :=
  match code with
  | [] => Out (Confirmed c) q n h
  | Try p::rest => let o := attempted p buf q in
      if succeeded o then execute rest (match o with ReadResult (Some bytes) => bytes | _ => buf end) q n (o::h)
      else Out (Failed p) q n (o::h)
  | Quarantine::rest => execute rest buf true n h
  | Advance::rest => execute rest buf q end_offset h
  | Release::rest => execute rest buf false n h end.
Definition run q n := execute program (FrameJoin.image c) q n [].

(* Independent contract for the whole call. No program, instruction or
   interpreter occurs in it. The failure point and complete observed prefix
   matter: a late check cannot retroactively repair an early acknowledgement. *)
Definition spec q n :=
  let img := FrameJoin.image c in
  let w := write_ok env img in let s := sync_ok env in let r := read_at env in
  let ok buf := verify_ref env (FrameJoin.expected c) buf in
  let h0 := [TriedOwner true] in let h1 := Sent img true :: h0 in
  let h2 := Synced true :: h1 in let h3 buf := ReadResult (Some buf) :: h2 in
  if negb (permitted q) then Out (Failed WriterCheck) q n [TriedOwner false]
  else if negb w then Out (Failed Write) true n (Sent img false :: h0)
  else if negb s then Out (Failed Sync) true n (Synced false :: h1)
  else match r with None => Out (Failed Readback) true n (ReadResult None :: h2)
  | Some buf => if negb (ok buf) then Out (Failed Verify) true n (Checked buf false :: h3 buf)
    else let eq := same buf img in let h4 := Compared buf eq :: Checked buf true :: h3 buf in
         if eq then Out (Confirmed c) false end_offset h4 else Out (Failed Compare) true n h4 end.
Theorem implements_spec q n : run q n = spec q n.
Proof.
  unfold run, spec, program. cbn [execute attempted succeeded].
  destruct (permitted q), (write_ok env (FrameJoin.image c)), (sync_ok env), (read_at env) as [buf|];
    simpl negb; try reflexivity.
  destruct (verify_ref env (FrameJoin.expected c) buf), (same buf (FrameJoin.image c)); reflexivity.
Qed.
Theorem confirmation_iff q n target : result (run q n) = Confirmed target <->
  target = c /\ permitted q = true /\ write_ok env (FrameJoin.image c) = true /\ sync_ok env = true /\
  read_at env = Some (FrameJoin.image c) /\ verify_ref env (FrameJoin.expected c) (FrameJoin.image c) = true.
Proof.
  rewrite implements_spec. unfold spec. destruct (permitted q), (write_ok env (FrameJoin.image c)),
    (sync_ok env), (read_at env) as [seen|]; simpl; try (split; [discriminate|intuition discriminate]).
  unfold same. destruct (frame_eq seen (FrameJoin.image c)) as [->|Ne];
    destruct (verify_ref env (FrameJoin.expected c) _) eqn:V; simpl; split;
    try (intros E; inversion E; auto); intuition congruence.
Qed.
Theorem io_failure_quarantines q n p : p <> WriterCheck -> result (run q n) = Failed p ->
  quarantined (run q n) = true /\ next (run q n) = n.
Proof.
  rewrite implements_spec. unfold spec. destruct (permitted q), (write_ok env (FrameJoin.image c)),
    (sync_ok env), (read_at env) as [seen|]; simpl; try intuition congruence.
  destruct (verify_ref env (FrameJoin.expected c) seen), (same seen (FrameJoin.image c)); simpl; intuition congruence.
Qed.
(* Project only confirmed knowledge. Never turn a sync error into a claim
   about absence on disk. The covered bit attests the submitted image at c's destination and
   generation. A covering fence is a backing contract, not a property of the Rust compiler or of readback from the host cache. *)
Definition project (covered:bool) (h:list observation) (before:list event) :=
  fold_right (fun o tail => match o with
    | Sent _ _ => FrameJoin.IssueWrite c :: tail
    | Synced true => if covered then FrameJoin.MediumFence c :: tail else tail | _ => tail end) before h.
Variable valid : reference -> frame -> Prop.
Theorem confirmed_refines q n target before slot covered :
  (sync_ok env = true -> covered = true) -> result (run q n) = Confirmed target ->
  FrameJoin.run valid before slot ->
  let after := project covered (log (run q n)) before in
  FrameJoin.run valid after slot /\ FrameJoin.fenced target after.
Proof.
  intros Cover H Run. apply confirmation_iff in H as [-> [A [B [C [D E]]]]]. specialize (Cover C); subst covered.
  rewrite implements_spec. unfold spec; rewrite A, B, C, D, E. unfold same. destruct (frame_eq _ _) as [_|Ne]; [|congruence].
  cbn [negb log project fold_right].
  split.
  - eapply FrameJoin.Next; [eapply FrameJoin.Next; [exact Run|apply FrameJoin.SWrite]|].
    apply FrameJoin.SFence; now left.
  - exists [], (FrameJoin.IssueWrite c :: before). split; [reflexivity|now left].
Qed.
End Producer.
