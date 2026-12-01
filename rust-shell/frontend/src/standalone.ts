import { mount } from 'svelte';
import Standalone from './Standalone.svelte';
import './styles.css';

mount(Standalone, { target: document.getElementById('app')! });
