(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List Strings.String.
Import ListNotations.
Inductive queue := High | Requests.
Inductive status := Active | Disabled | Reported.
Definition active s := match s with Active=>true|_=>false end.
Definition reported s := match s with Reported=>true|_=>false end.
Inductive cmd := Disable | Get.
Inductive action := Refuse | Quiet | Answer.
Definition decide done ask := if done:bool then Refuse else if ask:bool then Answer else Quiet.
Definition get c := match c with Get=>true|Disable=>false end.
Definition other q := match q with High=>Requests|Requests=>High end.
Record lane := {mode:status; cursor:nat}.
Definition queues := queue->lane.
Definition replace (s:queues) q v : queues := fun i=>match q,i with High,High|Requests,Requests=>v|_,_=>s i end.
Definition stop (s:queues) q c := let l:=s q in match decide(reported (mode l))(get c) with
 | Refuse=>None | Quiet=>Some(replace s q {|mode:=Disabled;cursor:=cursor l|},None)
 | Answer=>Some(replace s q {|mode:=Reported;cursor:=cursor l|},Some(cursor l)) end.
Lemma local_change s q c t r : stop s q c=Some(t,r) -> t(other q)=s(other q) /\ cursor(t q)=cursor(s q) /\ active(mode(t q))=false.
Proof. unfold stop;destruct (decide _ _);try discriminate;intros E;injection E as <- <-;destruct q;cbn;auto. Qed.
Theorem reply_exact s q c t v : stop s q c=Some(t,Some v) -> c=Get /\ v=cursor(s q) /\ mode(t q)=Reported.
Proof. unfold stop,decide;destruct(reported _);try discriminate;destruct c;cbn;try discriminate;intro E;injection E as <- <-;destruct q;auto. Qed.
Theorem no_second_ack s q c : mode(s q)=Reported -> stop s q c=None. Proof. intros E;unfold stop;rewrite E;reflexivity. Qed.
Definition schedule h r := List.filter (fun q=>match q with High=>h|Requests=>r end) [High;Requests].
Theorem visits_exact h r q : In q (schedule h r) <-> (match q with High=>h|Requests=>r end)=true.
Proof. destruct h,r,q;cbn;intuition congruence. Qed.
Definition advance (next:nat->nat) l := if active(mode l) then {|mode:=Active;cursor:=next(cursor l)|} else l.
Theorem stopped_stable next l : active(mode l)=false -> advance next l=l. Proof. unfold advance;intros H;rewrite H;reflexivity. Qed.
Inductive effect := DropEvents | DropExport | Reply.
Definition effects ask last := DropEvents :: (if ask:bool then (if last:bool then [DropExport;Reply] else [Reply]) else []).
Theorem last_reply_order : effects true true=[DropEvents;DropExport;Reply]. Proof. reflexivity. Qed.
Theorem quiet_no_reply last : ~ In Reply (effects false last). Proof. cbn;intuition discriminate. Qed.
Open Scope string_scope.
Definition visit_code l := match l with
 | [High;Requests]=>"self.service_turn()?" | [High]=>"FileTurn { hiprio: self.step_forget()?, requests: Ok(old_r) }"
 | [Requests]=>"FileTurn { hiprio: old_h, requests: self.step_lookup() }" | _=>"FileTurn { hiprio: old_h, requests: Ok(old_r) }" end.
Definition act a := match a with Refuse=>"StopAction::Refuse"|Quiet=>"StopAction::Quiet"|Answer=>"StopAction::Answer" end.
Set Printing Width 1000.
Redirect "stop-visits" Eval vm_compute in ("match (lanes[0].is_some(), lanes[1].is_some()) { (true, true) => "++visit_code(schedule true true)++", (true, false) => "++visit_code(schedule true false)++", (false, true) => "++visit_code(schedule false true)++", (false, false) => "++visit_code(schedule false false)++" }").
Redirect "stop-action" Eval vm_compute in ("if reported[i] { "++act(decide true false)++" } else if get { "++act(decide false true)++" } else { "++act(decide false false)++" }").
Definition code e := match e with DropEvents=>"drop(lanes[i].take());"|DropExport=>"drop(self);"|Reply=>"crate::file_control::send_base(socket, i, cursor)?;" end.
