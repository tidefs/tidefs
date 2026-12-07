(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
Inductive guard := WrongOwner | Unsupported.
Definition tests := [(WrongOwner,13);(Unsupported,95)].
Definition denied owner root plain t := match t with WrongOwner=>negb owner | Unsupported=>negb (root && plain) end.
Fixpoint first owner root plain xs : option N := match xs with []=>None|(t,e)::rest=>if denied owner root plain t then Some e else first owner root plain rest end.
Definition result owner root plain live := match first owner root plain tests with Some e=>e|None=>if live:bool then 0 else 5 end.
Theorem root_success_exact o r p l : result o r p l=0 <-> o=true /\ r=true /\ p=true /\ l=true.
Proof. destruct o,r,p,l;cbn; intuition discriminate. Qed.
Theorem denied_no_namespace r p : first false r p tests=Some 13. Proof. reflexivity. Qed.
(* Root and file GETATTR use the same fuse_attr layout and out wrapper in FileAttr. *)
Inductive op := Body | Header | Used | Release | Grant.
Definition writes ok := (if ok:bool then [Body] else [])++[Header;Used;Release].
Definition bytes ok:N := if ok:bool then 120 else 16.
Fixpoint run (xs:list op) (succeeds:op->bool) credits := match xs with
 | []=>credits | a::t=>if succeeds a then run t succeeds (match a with Grant=>credits+1|_=>credits end) else credits end.
Theorem no_lookup_credit ok succeeds n : run (writes ok) succeeds n=n.
Proof. destruct ok,(succeeds Body) eqn:B,(succeeds Header) eqn:H,(succeeds Used) eqn:U,(succeeds Release) eqn:R;cbn;rewrite ?B,?H,?U,?R;reflexivity. Qed.
Theorem error_has_no_body : ~In Body (writes false). Proof. cbn;intuition discriminate. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint(N.to_uint n).
Definition cond g := match g with WrongOwner=>"request_owner != owner"|Unsupported=>"node != 1 || flags != 0" end.
Fixpoint gates xs := match xs with []=>"{ None }" | (g,e)::t=>"if "++cond g++" { Some("++digits e++") } else "++gates t end.
Definition emit a := match a with Body=>"out.body(&body)?;"|Header=>"out.header(written, errno)?;"|Used=>"used.element(written)?;"|Release=>"used.release()?;"|Grant=>"unreachable!();" end.
Definition publish ok := "{ let written = "++digits (bytes ok)++"; "++String.concat " " (List.map emit (writes ok))++" Ok(()) }".
Set Printing Width 1000.
Redirect "attr-gate" Eval vm_compute in gates tests.
Redirect "attr-positive" Eval vm_compute in publish true.
Redirect "attr-negative" Eval vm_compute in publish false.
