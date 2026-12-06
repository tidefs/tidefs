(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Strings.String.
Import ListNotations.
Inductive queue := High | Requests.
Definition peer q := match q with High=>Requests|Requests=>High end.
Record lane := {cursor:nat;kick:nat;call:nat;error:option nat}.
Definition queues := queue->option lane.
Definition put (s:queues) q v : queues := fun i=>match q,i with High,High|Requests,Requests=>v|_,_=>s i end.
Definition forbidden include_call s := match s with None=>[]|Some l=>[kick l]++(if include_call:bool then [call l] else [])++(match error l with None=>[]|Some n=>[n] end) end.
Definition protected (s:queues) q := forbidden false (s q)++forbidden true (s(peer q)).
Definition replace (s:queues) q id valid : option queues := match s q with None=>None|Some l=>
 if (valid:bool) && negb(existsb (Nat.eqb id) (protected s q)) then Some(put s q (Some {|cursor:=cursor l;kick:=kick l;call:=id;error:=error l|})) else None end.
Theorem stopped s q id v : s q=None -> replace s q id v=None. Proof. intro H;unfold replace;rewrite H;reflexivity. Qed.
Theorem exact s q id v t : replace s q id v=Some t -> v=true /\ ~ In id (protected s q) /\ t(peer q)=s(peer q) /\ exists l,s q=Some l /\ t q=Some {|cursor:=cursor l;kick:=kick l;call:=id;error:=error l|}.
Proof. unfold replace;destruct(s q) as [l|] eqn:E;try discriminate;destruct(_ && _) eqn:G;try discriminate;intro H;injection H as <-;apply andb_true_iff in G as [V G];apply negb_true_iff in G;split;auto. split. intro I;assert (existsb (Nat.eqb id) (protected s q)=true) by (apply existsb_exists;exists id;split;[exact I|apply Nat.eqb_refl]);congruence. split;[destruct q;reflexivity|exists l;split;auto;destruct q;reflexivity]. Qed.
Theorem distinct_targets s q id v : In id (protected s q) -> replace s q id v=None.
Proof. intro I;destruct(replace s q id v) eqn:E;auto. apply exact in E as [_ [H _]];contradiction. Qed.
(* Lower the role set: current kick/error and all three peer roles, but not
   the current call, so reinstalling the same eventfd is legal. *)
Inductive role := Kick | Call | Error.
Definition roles same := [Kick]++(if same:bool then [] else [Call])++[Error].
Definition role_id l r := match r with Kick=>Some(kick l)|Call=>Some(call l)|Error=>error l end.
Definition ids s rs := match s with None=>[]|Some l=>flat_map(fun r=>match role_id l r with None=>[]|Some n=>[n] end) rs end.
Theorem role_set same s : ids s (roles same)=forbidden (negb same) s. Proof. destruct same,s as [[c k a [e|]]|];reflexivity. Qed.
Open Scope string_scope.
Definition field r := match r with Kick=>"Some(&lane.kick)"|Call=>"Some(&lane.call)"|Error=>"lane.error.as_ref()" end.
Definition render same := "["++String.concat ", " (List.map field (roles same))++"]".
Redirect "live-call-own" Eval vm_compute in render true.
Redirect "live-call-peer" Eval vm_compute in render false.
