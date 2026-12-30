import { Nav } from "@/components/Nav";
import { Hero } from "@/components/Hero";
import { Pricing } from "@/components/Pricing";
import { ComingFromGoogleTasks, Features, Footer, Install } from "@/components/Sections";

export default function Home() {
  return (
    <>
      <Nav />
      <main>
        <Hero />
        <Features />
        <ComingFromGoogleTasks />
        <Pricing />
        <Install />
      </main>
      <Footer />
    </>
  );
}
