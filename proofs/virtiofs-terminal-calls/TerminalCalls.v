(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia Strings.String.
From TideGuest Require Import Stop.
Import ListNotations.
(* Optional control traffic after the export and queue descriptors are gone.
   No model transition owns guest memory, a live queue or a call descriptor. *)
Inductive stage := Neither | Seen (q:queue).
Inductive result := Finished | More (next:stage) | Rejected.
Definition same a b := match a,b with High,High|Requests,Requests=>true|_,_=>false end.
Definition call previous q := match previous with Neither=>More(Seen q)|Seen other=>if same other q then Rejected else Finished end.
Inductive input := CleanEnd | IdleDeadline | PartialFault | OtherRequest | Call(q:queue)(event:bool).
Definition step s i := match i with CleanEnd|IdleDeadline=>Finished|Call q true=>call s q|_=>Rejected end.
Definition remaining s := match s with Neither=>2|Seen _=>1 end.
Theorem less s i t : step s i=More t -> remaining t<remaining s.
Proof. destruct s as [|a]; [idtac|destruct a];destruct i as [ | | | | b e ];try destruct b;try destruct e;simpl;intros H;try discriminate;inversion H;subst;simpl;lia. Qed.
Theorem second a b : step (Seen a)(Call b true)=Finished <-> a<>b.
Proof. destruct a,b;cbn;intuition congruence. Qed.
Theorem malformed s : step s PartialFault=Rejected /\ step s OtherRequest=Rejected /\ forall q,step s (Call q false)=Rejected. Proof. repeat split;reflexivity. Qed.
Theorem idle_is_optional s : step s IdleDeadline=Finished /\ step s CleanEnd=Finished. Proof. auto. Qed.
Inductive action := Worker (e:effect) | RetiredControl.
Definition sequence ended ask last := List.app (map Worker (effects ask last)) (if ended && ask && last then [RetiredControl] else []).
Theorem scope ended ask last : In RetiredControl (sequence ended ask last) <-> ended=true /\ ask=true /\ last=true.
Proof. destruct ended,ask,last;cbn;intuition discriminate. Qed.
Theorem after_release_and_reply : sequence true true true=[Worker DropEvents;Worker DropExport;Worker Reply;RetiredControl]. Proof. reflexivity. Qed.
(* A partial frame never gets a fresh deadline from the progress of one byte. *)
Definition budget (deadline now:nat) := deadline-now.
Theorem deadline_fixed end_ before after : before<=after -> budget end_ after<=budget end_ before.
Proof. unfold budget;lia. Qed.
Open Scope string_scope.
Definition act r := match r with More _=>"TerminalStep::Wait"|Rejected=>"TerminalStep::Reject"|Finished=>"TerminalStep::Done" end.
Redirect "terminal-call" Eval vm_compute in ("match previous { None => "++act(call Neither High)++", Some(old) if old == index => "++act(call (Seen High) High)++", Some(_) => "++act(call (Seen High) Requests)++" }").
Definition code a := match a with Worker e=>Stop.code e|RetiredControl=>"crate::file_control::retired_calls(socket)?;" end.
Definition emit ended ask last := String.concat " " (List.map code (sequence ended ask last)).
Set Printing Width 1000.
Redirect "terminal-release" Eval vm_compute in ("if !answer { "++emit false false false++" } else if last { let ended = self.phase == SessionPhase::Destroyed; "++emit false true true++" if ended { "++code RetiredControl++" } return Ok(bases); } else { "++emit false true false++" }").
