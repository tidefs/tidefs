(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List Strings.String.
From TideGuest Require Import Activation.
Import ListNotations.
Inductive lane := High | Requests.
Definition peer q := match q with High=>Requests|Requests=>High end.
Definition slots := lane->option nat.
Definition set (s:slots) q v : slots := fun i=>match q,i with High,High|Requests,Requests=>v|_,_=>s i end.
Definition eligible (s:image) (_:slots) := ready s.
Theorem optional s a b : eligible s a=eligible s b. Proof. reflexivity. Qed.
Theorem still_requires_every_slot s a : eligible s a=true <-> forall k,s k=true. Proof. apply ready_exact. Qed.
Inductive outcome := Completed | FilesystemErrno | QueueFault.
Definition failed o := match o with QueueFault=>true|_=>false end.
Definition notify (failed present:bool) := failed && present.
Definition report (s:slots) q o := match s q with Some fd=>if notify(failed o) true then [fd] else []|None=>[] end.
Theorem exact_target s q o fd : report s q o=[fd] <-> s q=Some fd /\ o=QueueFault.
Proof. unfold report;destruct(s q) as [x|];destruct o;cbn;split;intros H;try discriminate;intuition congruence. Qed.
Theorem peer_independent s q o replacement : report (set s (peer q) replacement) q o=report s q o. Proof. destruct q;reflexivity. Qed.
Theorem stop_silences s q o : report(set s q None) q o=[]. Proof. destruct q;reflexivity. Qed.
Definition observe s q o := (report s q o,o).
Theorem does_not_mask s q o : snd(observe s q o)=o. Proof. reflexivity. Qed.
Open Scope string_scope.
Inductive check := Failed | Installed.
Definition checks := [Failed;Installed].
Definition eval (a b:bool) c : bool := match c with Failed=>a|Installed=>b end.
Theorem check_exact a b : forallb (eval a b) checks=notify a b. Proof. destruct a,b;reflexivity. Qed.
Definition token c := match c with Failed=>"result.is_err()"|Installed=>"error.is_some()" end.
Redirect "queue-error-notify" Eval vm_compute in String.concat " && " (List.map token checks).
